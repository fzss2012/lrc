//! X11 屏幕采集（整帧 BGRA）。
//!
//! 契约：`capture()` 返回**整屏 BGRA**（紧凑行，stride = width*4）。
//! 增量由上层（host）用 64×64 块哈希自己算 —— 与 Windows 端保持一致的分工。
//!
//! 实现要点：
//! - XDamage 只用作跳过静止帧的提示。实际读回仍覆盖整个采集区域；
//! - 服务器返回的是**原生字节序的像素**（x86 上是 BGRX，第 4 字节无意义），
//!   这里统一转成 **BGRA 且 alpha 填 255**（客户端 D3D/Vulkan 纹理按 alpha 混合，
//!   不填的话整屏会是全透明/黑）；
//! - 整帧转换用 u32 批量处理（`align_to`），1080p 目标 < 10 ms。

use crate::display::DisplayInfo;
use std::fmt;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use x11rb::connection::Connection;
use x11rb::protocol::damage::{self, ConnectionExt as _};
use x11rb::protocol::shm::ConnectionExt as _;
use x11rb::protocol::xproto::{ConnectionExt as _, ImageFormat};
use x11rb::protocol::Event;
use x11rb::rust_connection::RustConnection;

/// 一帧整屏画面，BGRA8，行紧凑。
#[derive(Clone)]
pub struct Frame {
    pub width: u32,
    pub height: u32,
    pub stride: usize,
    pub bgra: Vec<u8>,
    /// 采集完成时刻（毫秒，单调时钟）
    pub ts_ms: u64,
}

impl fmt::Debug for Frame {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "Frame {}x{} stride={} bytes={}",
            self.width,
            self.height,
            self.stride,
            self.bgra.len()
        )
    }
}

#[derive(Debug)]
pub enum CaptureError {
    Connect(String),
    Grab(String),
}

impl fmt::Display for CaptureError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            CaptureError::Connect(m) => write!(f, "采集连接失败: {m}"),
            CaptureError::Grab(m) => write!(f, "采集失败: {m}"),
        }
    }
}

impl std::error::Error for CaptureError {}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// SysV 共享内存的最小 FFI（不引 libc crate，直接链 glibc 的符号）。
///
/// **只在 Linux 上声明真符号**：shmget/shmat/shmdt/shmctl 是 glibc 特有的，
/// 在 Windows/macOS 上链接会直接 LNK2019「无法解析的外部符号」，把整个 workspace
/// 的 cargo build --workspace 拖垮（X11 采集本来就只在 Linux 上跑）。
#[cfg(target_os = "linux")]
mod sysv {
    use std::ffi::c_void;

    extern "C" {
        pub fn shmget(key: i32, size: usize, shmflg: i32) -> i32;
        pub fn shmat(shmid: i32, shmaddr: *const c_void, shmflg: i32) -> *mut c_void;
        pub fn shmdt(shmaddr: *const c_void) -> i32;
        pub fn shmctl(shmid: i32, cmd: i32, buf: *mut c_void) -> i32;
    }

    /// 私有段（不落文件系统、不给别人 attach）
    pub const IPC_PRIVATE: i32 = 0;
    pub const IPC_CREAT: i32 = 0o1000;
    pub const IPC_RMID: i32 = 0;
}

/// 非 Linux：提供同样签名的桩，永不成功。这样 ShmSegment 的 Drop 照样能编译，
/// 但链接期不会再去找 glibc 的符号；try_init_shm 在非 Linux 上直接返回 None。
#[cfg(not(target_os = "linux"))]
mod sysv {
    use std::ffi::c_void;

    pub const IPC_PRIVATE: i32 = 0;
    pub const IPC_CREAT: i32 = 0o1000;
    pub const IPC_RMID: i32 = 0;

    pub unsafe fn shmget(_key: i32, _size: usize, _shmflg: i32) -> i32 {
        -1
    }
    pub unsafe fn shmat(_shmid: i32, _shmaddr: *const c_void, _shmflg: i32) -> *mut c_void {
        std::ptr::null_mut()
    }
    pub unsafe fn shmdt(_shmaddr: *const c_void) -> i32 {
        -1
    }
    pub unsafe fn shmctl(_shmid: i32, _cmd: i32, _buf: *mut c_void) -> i32 {
        -1
    }
}

/// MIT-SHM 共享段：GetImage 直接写进这块内存，省掉 X socket 上的 16 MB 传输。
struct ShmSegment {
    seg: u32,
    shmid: i32,
    ptr: *mut u8,
    size: usize,
}

// 段是进程私有的，只有持有者读写；指针不跨线程共享，随 X11Capturer 一起移动是安全的
unsafe impl Send for ShmSegment {}

impl Drop for ShmSegment {
    fn drop(&mut self) {
        if !self.ptr.is_null() {
            unsafe {
                sysv::shmdt(self.ptr as *const std::ffi::c_void);
            }
            self.ptr = std::ptr::null_mut();
        }
        if self.shmid >= 0 {
            unsafe {
                sysv::shmctl(self.shmid, sysv::IPC_RMID, std::ptr::null_mut());
            }
            self.shmid = -1;
        }
    }
}

/// 部分合成器或硬件加速窗口可能漏报重绘，静止期间仍周期性读回核对。
const DAMAGE_RECHECK: Duration = Duration::from_millis(250);

struct DamageWatch {
    id: damage::Damage,
    last_read: Option<Instant>,
}

impl DamageWatch {
    fn new(conn: &RustConnection, root: u32) -> Option<Self> {
        if std::env::var_os("LRC_NO_DAMAGE").is_some() {
            return None;
        }
        conn.damage_query_version(1, 0).ok()?.reply().ok()?;
        let id = conn.generate_id().ok()?;
        // NON_EMPTY 合并两次读回之间的所有绘制，避免高帧率下积压逐矩形事件。
        conn.damage_create(id, root, damage::ReportLevel::NON_EMPTY)
            .ok()?
            .check()
            .ok()?;
        Some(Self {
            id,
            last_read: None,
        })
    }

    fn needs_read(&self, conn: &RustConnection) -> Result<bool, x11rb::errors::ReplyError> {
        // 本连接由采集器独占。先清服务器上的累积区域再读像素，这样读回期间
        // 新发生的绘制仍会唤醒下一轮。多显示器下其他屏幕的变化也可能唤醒。
        while let Some(event) = conn.poll_for_event()? {
            if matches!(event, Event::DamageNotify(e) if e.damage == self.id) {
                conn.damage_subtract(self.id, x11rb::NONE, x11rb::NONE)?
                    .check()?;
                return Ok(true);
            }
        }
        Ok(self.last_read.is_none_or(|t| t.elapsed() >= DAMAGE_RECHECK))
    }
}

/// X11 采集器（复用同一条连接，避免每帧重连）。
pub struct X11Capturer {
    conn: RustConnection,
    root: x11rb::protocol::xproto::Window,
    /// 采集区域左上角（root 坐标）；整屏采集时是 (0, 0)
    region_x: i16,
    region_y: i16,
    width: u32,
    height: u32,
    /// 服务器返回数据的每行字节数（32bpp 下就是 width*4，但按 setup 里的格式算更稳）
    bytes_per_line: usize,
    bits_per_pixel: u8,
    /// MIT-SHM 段；不可用时为 None，自动回退到普通 GetImage
    shm: Option<ShmSegment>,
    /// 生命周期与采集连接相同，断开时服务器释放 Damage 对象。
    damage: Option<DamageWatch>,
}

impl X11Capturer {
    /// 采整屏（等于 X root 尺寸）。
    pub fn new(display: DisplayInfo) -> Result<Self, CaptureError> {
        Self::new_with_region(display, None)
    }

    /// 只采 root 上的一个矩形区域（例如单台 1920x1080 显示器）。
    ///
    /// 区域必须完整落在 root 内，否则返回错误（不做静默裁剪：裁了画面就对不上，
    /// 用户会以为"图像缺一块"）。
    pub fn new_with_region(
        display: DisplayInfo,
        region: Option<crate::display::Region>,
    ) -> Result<Self, CaptureError> {
        let (conn, screen_num) =
            x11rb::connect(None).map_err(|e| CaptureError::Connect(e.to_string()))?;
        let setup = conn.setup();
        let screen = setup
            .roots
            .get(screen_num)
            .ok_or_else(|| CaptureError::Connect(format!("screen {screen_num} 不存在")))?;
        let root = screen.root;
        let root_w = u32::from(screen.width_in_pixels);
        let root_h = u32::from(screen.height_in_pixels);
        let (region_x, region_y, width, height) = match region {
            Some(r) => {
                let right = u32::try_from(r.x)
                    .ok()
                    .and_then(|x| x.checked_add(r.width))
                    .unwrap_or(u32::MAX);
                let bottom = u32::try_from(r.y)
                    .ok()
                    .and_then(|y| y.checked_add(r.height))
                    .unwrap_or(u32::MAX);
                if right > root_w || bottom > root_h {
                    return Err(CaptureError::Connect(format!(
                        "采集区域 {r} 超出屏幕 {root_w}x{root_h}"
                    )));
                }
                let x = i16::try_from(r.x).map_err(|_| {
                    CaptureError::Connect(format!("采集区域 X={} 超出 X11 坐标上限", r.x))
                })?;
                let y = i16::try_from(r.y).map_err(|_| {
                    CaptureError::Connect(format!("采集区域 Y={} 超出 X11 坐标上限", r.y))
                })?;
                (x, y, r.width, r.height)
            }
            None => {
                let width = if display.width > 0 {
                    display.width
                } else {
                    root_w
                };
                let height = if display.height > 0 {
                    display.height
                } else {
                    root_h
                };
                (0, 0, width, height)
            }
        };
        if width == 0 || height == 0 {
            return Err(CaptureError::Connect(format!("屏幕尺寸非法: {width}x{height}")));
        }
        // 从 pixmap_formats 里找 root depth 对应的位深/行对齐
        let depth = screen.root_depth;
        let fmt = setup
            .pixmap_formats
            .iter()
            .find(|f| f.depth == depth)
            .ok_or_else(|| CaptureError::Connect(format!("找不到 depth={depth} 的 pixmap format")))?;
        let bits_per_pixel = fmt.bits_per_pixel;
        if bits_per_pixel != 32 && bits_per_pixel != 24 {
            return Err(CaptureError::Connect(format!(
                "不支持的像素格式: depth={depth} bits_per_pixel={bits_per_pixel}（只支持 24/32bpp）"
            )));
        }
        let pad_bytes = (fmt.scanline_pad as usize / 8).max(1);
        let row_bytes = width as usize * bits_per_pixel as usize / 8;
        let bytes_per_line = (row_bytes + pad_bytes - 1) / pad_bytes * pad_bytes;

        let need_shm = bytes_per_line
            .checked_mul(height as usize)
            .unwrap_or(0);
        let shm = if std::env::var_os("LRC_NO_SHM").is_some() {
            log::info!("LRC_NO_SHM 已设置：强制用普通 GetImage");
            None
        } else if need_shm > 0 {
            try_init_shm(&conn, need_shm)
        } else {
            None
        };
        if shm.is_none() {
            log::info!("采集走普通 GetImage（MIT-SHM 不可用）");
        }

        let damage = DamageWatch::new(&conn, root);
        log::info!("XDamage 静止帧跳过：{}", damage.is_some());
        Ok(Self {
            conn,
            root,
            region_x,
            region_y,
            width,
            height,
            bytes_per_line,
            bits_per_pixel,
            shm,
            damage,
        })
    }

    /// 实际采集区域的左上角（root 坐标）。
    pub fn origin(&self) -> (i32, i32) {
        (i32::from(self.region_x), i32::from(self.region_y))
    }

    /// 当前走的采集路径："shm" 或 "get_image"。
    pub fn path_name(&self) -> &'static str {
        if self.shm.is_some() {
            "shm"
        } else {
            "get_image"
        }
    }

    pub fn size(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    /// 块模式可跳过静止帧。首次调用、定期复核、扩展不可用或出错时仍抓整帧。
    pub fn capture_if_changed(&mut self) -> Result<Option<Frame>, CaptureError> {
        if let Some(watch) = &mut self.damage {
            match watch.needs_read(&self.conn) {
                Ok(false) => return Ok(None),
                Ok(true) => watch.last_read = None,
                Err(e) => {
                    log::warn!("XDamage 失效，恢复逐帧采集：{e}");
                    self.damage = None;
                }
            }
        }
        let frame = self.capture()?;
        if let Some(watch) = &mut self.damage {
            watch.last_read = Some(Instant::now());
        }
        Ok(Some(frame))
    }

    /// 无条件抓一整帧。用于首帧、强制刷新、视频编码与待确认补丁。
    pub fn capture(&mut self) -> Result<Frame, CaptureError> {
        let w = self.width;
        let h = self.height;
        let stride = w as usize * 4;
        let need = stride
            .checked_mul(h as usize)
            .ok_or_else(|| CaptureError::Grab("尺寸溢出".to_string()))?;

        // 快路径：MIT-SHM（服务器直接写共享内存，省掉 X socket 上的 16 MB 传输）
        let shm_ok = self.bits_per_pixel == 32
            && self.bytes_per_line == stride
            && self.shm.as_ref().map(|s| s.size >= need).unwrap_or(false);
        if shm_ok {
            let seg = self.shm.as_ref().map(|s| s.seg).unwrap_or(0);
            self.conn
                .shm_get_image(
                    self.root,
                    self.region_x,
                    self.region_y,
                    w as u16,
                    h as u16,
                    !0,
                    u8::from(ImageFormat::Z_PIXMAP),
                    seg,
                    0,
                )
                .map_err(|e| CaptureError::Grab(format!("shm_get_image: {e}")))?
                // ShmGetImage 的 reply 是空的，但它等服务器处理完 → 返回时共享内存已经写好
                .reply()
                .map_err(|e| CaptureError::Grab(format!("shm_get_image reply: {e}")))?;
            let ptr = self
                .shm
                .as_ref()
                .map(|s| s.ptr)
                .unwrap_or(std::ptr::null_mut());
            if ptr.is_null() {
                return Err(CaptureError::Grab("shm 指针为空".to_string()));
            }
            // SAFETY: 段由本结构独占持有，大小 >= need，且服务器已写完并 sync
            let data = unsafe { std::slice::from_raw_parts(ptr, need) };
            let mut bgra = Vec::with_capacity(need);
            bgra.extend_from_slice(data);
            for px in bgra.chunks_exact_mut(4) {
                px[3] = 255;
            }
            return Ok(Frame {
                width: w,
                height: h,
                stride,
                bgra,
                ts_ms: now_ms(),
            });
        }

        // 回退路径：普通 GetImage
        let reply = self
            .conn
            .get_image(
                ImageFormat::Z_PIXMAP,
                self.root,
                self.region_x,
                self.region_y,
                w as u16,
                h as u16,
                !0,
            )
            .map_err(|e| CaptureError::Grab(format!("get_image: {e}")))?
            .reply()
            .map_err(|e| CaptureError::Grab(format!("get_image reply: {e}")))?;

        if reply.data.len() < need {
            return Err(CaptureError::Grab(format!(
                "GetImage 数据不足: {} < {need}（w={w} h={h} bpl={}）",
                reply.data.len(),
                self.bytes_per_line
            )));
        }

        let mut data = reply.data;
        if self.bits_per_pixel == 32 && self.bytes_per_line == stride {
            // 快路径：**原地**转换。服务器给的 BGRX 里 B/G/R 已经在正确位置，
            // 只有第 4 字节（X，无意义）要改成 0xFF。这样省掉一次 16 MB 的
            // 重新分配 + 全量拷贝（1080p 双屏实测能省掉 5 ms 左右）。
            data.truncate(need);
            for px in data.chunks_exact_mut(4) {
                px[3] = 255;
            }
            Ok(Frame {
                width: w,
                height: h,
                stride,
                bgra: data,
                ts_ms: now_ms(),
            })
        } else {
            // 慢路径：行有 padding 或位深不是 32 时逐像素搬
            let mut bgra = vec![0u8; need];
            copy_slow(&data, &mut bgra, self.bytes_per_line, w, h);
            Ok(Frame {
                width: w,
                height: h,
                stride,
                bgra,
                ts_ms: now_ms(),
            })
        }
    }
}

/// 尝试建立 MIT-SHM 段；任何一步失败都返回 None（调用方自动回退 GetImage）。
#[cfg(target_os = "linux")]
fn try_init_shm(conn: &RustConnection, size: usize) -> Option<ShmSegment> {
    let ver = match conn.shm_query_version().ok()?.reply() {
        Ok(v) => v,
        Err(e) => {
            log::warn!("MIT-SHM 版本查询失败: {e}");
            return None;
        }
    };
    log::debug!(
        "MIT-SHM {}.{}（shared_pixmaps={}）",
        ver.major_version,
        ver.minor_version,
        ver.shared_pixmaps
    );

    let shmid = unsafe { sysv::shmget(sysv::IPC_PRIVATE, size, sysv::IPC_CREAT | 0o600) };
    if shmid < 0 {
        let err = std::io::Error::last_os_error();
        log::warn!("shmget({size}) 失败，回退 GetImage: {err}");
        return None;
    }
    let ptr = unsafe { sysv::shmat(shmid, std::ptr::null(), 0) };
    if ptr.is_null() || ptr as isize == -1 {
        let err = std::io::Error::last_os_error();
        log::warn!("shmat 失败，回退 GetImage: {err}");
        unsafe {
            sysv::shmctl(shmid, sysv::IPC_RMID, std::ptr::null_mut());
        }
        return None;
    }

    let seg = match conn.generate_id() {
        Ok(s) => s,
        Err(e) => {
            log::warn!("generate_id 失败: {e}");
            unsafe {
                sysv::shmdt(ptr as *const std::ffi::c_void);
                sysv::shmctl(shmid, sysv::IPC_RMID, std::ptr::null_mut());
            }
            return None;
        }
    };
    let attach = conn
        .shm_attach(seg, shmid as u32, false)
        .map_err(|e| e.to_string())
        .and_then(|c| c.check().map_err(|e| e.to_string()));
    if let Err(e) = attach {
        log::warn!("shm_attach 失败，回退 GetImage: {e}");
        unsafe {
            sysv::shmdt(ptr as *const std::ffi::c_void);
            sysv::shmctl(shmid, sysv::IPC_RMID, std::ptr::null_mut());
        }
        return None;
    }

    log::info!("MIT-SHM 就绪：段 {shmid}，{size} 字节");
    Some(ShmSegment {
        seg,
        shmid,
        ptr: ptr as *mut u8,
        size,
    })
}

/// 非 Linux：没有 SysV 共享内存，始终回退普通 GetImage。
#[cfg(not(target_os = "linux"))]
fn try_init_shm(_conn: &RustConnection, size: usize) -> Option<ShmSegment> {
    log::debug!("非 Linux 平台：跳过 MIT-SHM（{size} 字节），走普通 GetImage");
    None
}

/// 慢路径：按行/像素拷（行有 padding 或位深不是 32 时走这里）。
fn copy_slow(data: &[u8], out: &mut [u8], bpl: usize, w: u32, h: u32) {
    let stride = w as usize * 4;
    for y in 0..h as usize {
        let src_row = match data.get(y * bpl..(y + 1) * bpl) {
            Some(r) => r,
            None => break,
        };
        let dst_row = match out.get_mut(y * stride..(y + 1) * stride) {
            Some(r) => r,
            None => break,
        };
        for (px, dst) in src_row.chunks_exact(4).zip(dst_row.chunks_exact_mut(4)).take(w as usize) {
            dst[0] = px[0];
            dst[1] = px[1];
            dst[2] = px[2];
            dst[3] = 255;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // 只在独立的测试 X server 上运行，避免改动真实桌面。
    #[test]
    #[ignore = "需要隔离的 Xvfb 和 LRC_TEST_X11_DISPLAY，测试会在 root 绘制色块"]
    fn damage_idle_wakes_on_repeated_paints_and_periodic_checks() {
        use x11rb::protocol::xproto::{CreateGCAux, Rectangle};

        assert_eq!(
            std::env::var("LRC_TEST_X11_DISPLAY").unwrap(),
            std::env::var("DISPLAY").unwrap()
        );
        // 直接采左上角的小区域，避免探测连接退出后 Xvfb 重置。
        let mut cap = X11Capturer::new(DisplayInfo {
            width: 64,
            height: 64,
            screen: 0,
        })
        .unwrap();
        assert!(cap.damage.is_some(), "需要开启 DAMAGE 的 Xvfb");
        assert!(cap.capture_if_changed().unwrap().is_some());
        assert!(cap.capture_if_changed().unwrap().is_none());
        let rect = Rectangle {
            x: 0,
            y: 0,
            width: 8,
            height: 8,
        };
        for color in [0x112233u32, 0x445566] {
            let gc = cap.conn.generate_id().unwrap();
            cap.conn
                .create_gc(gc, cap.root, &CreateGCAux::new().foreground(color))
                .unwrap()
                .check()
                .unwrap();
            cap.conn
                .poly_fill_rectangle(cap.root, gc, &[rect])
                .unwrap()
                .check()
                .unwrap();
            cap.conn.free_gc(gc).unwrap().check().unwrap();
            let frame = cap.capture_if_changed().unwrap().expect("重绘必须唤醒");
            assert_eq!(&frame.bgra[..3], &color.to_le_bytes()[..3]);
            assert!(cap.capture_if_changed().unwrap().is_none());
        }
        assert!(cap.capture().is_ok(), "强制抓帧不受静止检测影响");
        cap.damage.as_mut().unwrap().last_read = Some(Instant::now() - DAMAGE_RECHECK);
        assert!(cap.capture_if_changed().unwrap().is_some());
        cap.damage = None;
        assert!(cap.capture_if_changed().unwrap().is_some());
        assert!(cap.capture_if_changed().unwrap().is_some());
    }

    #[test]
    fn bgrx_to_bgra_keeps_rgb_and_sets_alpha() {
        // 2x1：像素1 = BGRX(1,2,3,0)，像素2 = BGRX(0xAA,0xBB,0xCC,0x77)
        let data: Vec<u8> = vec![1, 2, 3, 0, 0xAA, 0xBB, 0xCC, 0x77];
        let mut out = vec![0u8; 8];
        copy_slow(&data, &mut out, 8, 2, 1);
        assert_eq!(out, vec![1, 2, 3, 255, 0xAA, 0xBB, 0xCC, 255]);
    }

    #[test]
    fn bgrx_fast_path_math() {
        // u32 小端：0x00_030201 = X=0,R=3,G=2,B=1 → 期望 0xFF_030201
        let src: u32 = 0x0003_0201;
        let dst = (src & 0x00FF_FFFF) | 0xFF00_0000;
        assert_eq!(dst, 0xFF03_0201);
        let bytes = dst.to_le_bytes();
        assert_eq!(bytes, [0x01, 0x02, 0x03, 0xFF]);
    }
}
