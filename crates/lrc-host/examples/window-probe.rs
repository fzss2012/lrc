//! 窗口模式被控端联调探针（不是产品代码）。
//!
//! 目的：在没有 PICO/Harmony 真机的情况下，用真实 lrc-host 把窗口模式对端契约
//! C1–C7 跑一遍，并把"老客户端兼容"（不发 ClientCaps）也验证掉。
//!
//! 用法：
//!   cargo run -p lrc-host --example window-probe -- \\
//!       --addr 127.0.0.1:7800 --password 1234 [--legacy] [--x 120 --y 90 -w 640 -h 480]
//!
//! 它自己创建一个可见窗口（标题 lrc-window-probe）当作被投送目标，然后：
//!   1. 发 ClientCaps（WINDOW_MODE 等），等 HostCaps；
//!   2. 等 WindowList，按标题找到自己的窗口；
//!   3. SelectWindow(id) → 断言 CaptureRect（origin/尺寸）后紧跟 FULL 帧；
//!   4. 发 MouseMove 本地坐标 → 断言 CursorPos 回到同一本地坐标（C4 origin 偏移）；
//!   5. 刷新列表 / 未知 id / 回桌面 三条路径；
//!   6. --legacy：不发 caps，断言没有 HostCaps/WindowList/视频/音频，但块模式帧照常。
//!
//! 退出码：0 = 全部通过；1 = 有失败项。

use std::time::{Duration, Instant};

use hmac::{Hmac, Mac};
use lrc_proto::{
    capture_reason, feature_bits, frame_flags, AuthRequest, Caps, ClientHello, CursorPos, Message,
    Ping, PROTO_VERSION_V1, WINDOW_DESKTOP, WINDOW_REFRESH,
};
use sha2::Sha256;

type HmacSha256 = Hmac<Sha256>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mode {
    /// 新客户端：发 ClientCaps，验证窗口模式全链路
    Caps,
    /// 老客户端：不发 ClientCaps，验证 legacy 兼容（CAPABILITIES.md §4 用例 1）
    Legacy,
}

#[derive(Debug)]
struct Opts {
    addr: String,
    password: String,
    mode: Mode,
    x: i32,
    y: i32,
    width: i32,
    height: i32,
}

impl Default for Opts {
    fn default() -> Self {
        Self {
            addr: "127.0.0.1:7800".to_string(),
            password: "1234".to_string(),
            mode: Mode::Caps,
            x: 120,
            y: 90,
            width: 640,
            height: 480,
        }
    }
}

fn parse_args() -> Result<Opts, Box<dyn std::error::Error>> {
    let mut opts = Opts::default();
    let argv: Vec<String> = std::env::args().skip(1).collect();
    let mut i = 0usize;
    while i < argv.len() {
        let key = argv[i].clone();
        let mut value = || -> Result<String, Box<dyn std::error::Error>> {
            i += 1;
            argv.get(i)
                .cloned()
                .ok_or_else(|| format!("{key} 缺少取值").into())
        };
        match key.as_str() {
            "--addr" => opts.addr = value()?,
            "--password" => opts.password = value()?,
            "--legacy" => opts.mode = Mode::Legacy,
            "--x" => opts.x = value()?.parse()?,
            "--y" => opts.y = value()?.parse()?,
            "-w" | "--width" => opts.width = value()?.parse()?,
            "-h" | "--height" => opts.height = value()?.parse()?,
            "--help" => {
                println!("window-probe --addr <IP:PORT> --password <PASS> [--legacy] [--x N --y N -w N -h N]");
                std::process::exit(0);
            }
            other => return Err(format!("未知参数 {other}").into()),
        }
        i += 1;
    }
    Ok(opts)
}

// ---------------------------------------------------------------- 测试窗口

const PROBE_TITLE: &str = "lrc-window-probe";

fn spawn_test_window(x: i32, y: i32, w: i32, h: i32) -> std::sync::mpsc::Receiver<()> {
    let (ready_tx, ready_rx) = std::sync::mpsc::channel();
    std::thread::Builder::new()
        .name("probe-window".into())
        .spawn(move || unsafe { run_test_window(x, y, w, h, ready_tx) })
        .expect("spawn window thread");
    ready_rx
}

#[cfg(windows)]
unsafe fn run_test_window(x: i32, y: i32, w: i32, h: i32, ready: std::sync::mpsc::Sender<()>) {
    use windows::core::PCWSTR;
    use windows::Win32::Foundation::{COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, WPARAM};
    use windows::Win32::Graphics::Gdi::{
        BeginPaint, CreateSolidBrush, DeleteObject, EndPaint, FillRect, GetStockObject,
        UpdateWindow, BLACK_BRUSH, HBRUSH, HGDIOBJ, PAINTSTRUCT,
    };
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DefWindowProcW, DispatchMessageW, GetClientRect, GetMessageW, LoadCursorW,
        PostQuitMessage, RegisterClassW, ShowWindow, TranslateMessage, CS_HREDRAW, CS_VREDRAW,
        IDC_ARROW, MSG, SW_SHOWNORMAL, WINDOW_EX_STYLE, WM_DESTROY, WM_PAINT, WNDCLASSW,
        WS_OVERLAPPEDWINDOW,
    };

    unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
        match msg {
            WM_PAINT => {
                let mut ps = PAINTSTRUCT::default();
                let hdc = BeginPaint(hwnd, &mut ps);
                let mut rc = windows::Win32::Foundation::RECT::default();
                let _ = GetClientRect(hwnd, &mut rc);
                let brush = CreateSolidBrush(COLORREF(0x0030_8040));
                FillRect(hdc, &rc, brush);
                let _ = DeleteObject(HGDIOBJ(brush.0));
                let _ = EndPaint(hwnd, &ps);
                LRESULT(0)
            }
            WM_DESTROY => {
                PostQuitMessage(0);
                LRESULT(0)
            }
            _ => DefWindowProcW(hwnd, msg, wp, lp),
        }
    }

    let module = GetModuleHandleW(PCWSTR::null()).expect("GetModuleHandleW");
    let hinstance = HINSTANCE(module.0);
    let class_name = windows::core::w!("lrc_window_probe_class");
    let class = WNDCLASSW {
        style: CS_HREDRAW | CS_VREDRAW,
        lpfnWndProc: Some(wndproc),
        hInstance: hinstance,
        // 必须给类光标：否则鼠标停在这个窗口上时系统会把光标隐藏，
        // C4 校验（CursorPos.visible）就永远拿不到 true。
        hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
        // 背景用系统色画（+1 = Win32 约定），WM_PAINT 里再涂成绿色
        hbrBackground: HBRUSH(GetStockObject(BLACK_BRUSH).0),
        lpszClassName: class_name,
        ..Default::default()
    };
    let _ = RegisterClassW(&class);
    let hwnd = CreateWindowExW(
        WINDOW_EX_STYLE(0),
        class_name,
        windows::core::w!("lrc-window-probe"),
        WS_OVERLAPPEDWINDOW,
        x,
        y,
        w,
        h,
        None,
        None,
        Some(hinstance),
        None,
    )
    .expect("CreateWindowExW");
    let _ = ShowWindow(hwnd, SW_SHOWNORMAL);
    let _ = UpdateWindow(hwnd);
    let _ = ready.send(());

    let mut msg = MSG::default();
    loop {
        let ret = GetMessageW(&mut msg, None, 0, 0);
        if ret.0 <= 0 {
            break;
        }
        let _ = TranslateMessage(&msg);
        DispatchMessageW(&msg);
    }
}

#[cfg(not(windows))]
unsafe fn run_test_window(_x: i32, _y: i32, _w: i32, _h: i32, _ready: std::sync::mpsc::Sender<()>) {
    eprintln!("window-probe 只支持 Windows");
}

// ---------------------------------------------------------------- 协议小工具

fn hmac_sha256(key: &[u8], msg: &[u8]) -> [u8; 32] {
    let mut mac = HmacSha256::new_from_slice(key).expect("hmac key");
    mac.update(msg);
    let tag = mac.finalize().into_bytes();
    let mut out = [0u8; 32];
    out.copy_from_slice(&tag);
    out
}

/// 读到的消息摘要（Message 借用缓冲，转成自有类型保存）。
#[derive(Debug)]
enum Event {
    HostCaps(Caps),
    WindowList(Vec<(u32, i32, i32, u32, u32, u8, String)>),
    CaptureRect(lrc_proto::CaptureRect),
    /// FULL 帧：blocks_x / blocks_y / block_size
    FullFrame {
        blocks_x: u16,
        blocks_y: u16,
        block_size: u16,
    },
    Frame,
    VideoAu,
    Audio,
    Cursor(CursorPos),
    Displays,
    Ping,
    Ended,
    #[allow(dead_code)]
    Other(u8),
}

struct Client {
    writer: lrc_transport::ConnWriter,
    reader: lrc_transport::ConnReader,
    buf: Vec<u8>,
}

impl Client {
    fn send(&mut self, msg: &Message<'_>) -> Result<(), String> {
        self.writer.send(&msg.encode()).map_err(|e| e.to_string())
    }

    /// 收一条消息并记录成 Event；读超时（已经设了 200ms）返回 None。
    fn next(&mut self) -> Result<Option<Event>, String> {
        match self.reader.recv(&mut self.buf) {
            Ok(Some(n)) => {
                let msg = Message::decode(&self.buf[..n]).map_err(|e| format!("解码失败：{e}"))?;
                let ev = match msg {
                    Message::HostCaps(c) => Event::HostCaps(c),
                    Message::WindowList(list) => Event::WindowList(
                        list.iter()
                            .map(|w| (w.id, w.x, w.y, w.width, w.height, w.flags, w.title.clone()))
                            .collect(),
                    ),
                    Message::CaptureRect(r) => Event::CaptureRect(r),
                    Message::VideoFrame(f) => {
                        if f.is_full() || f.flags & frame_flags::KEY != 0 {
                            Event::FullFrame {
                                blocks_x: f.blocks_x,
                                blocks_y: f.blocks_y,
                                block_size: f.block_size,
                            }
                        } else {
                            Event::Frame
                        }
                    }
                    Message::VideoAu(_) => Event::VideoAu,
                    Message::AudioFrame(_) => Event::Audio,
                    Message::CursorPos(p) => Event::Cursor(p),
                    Message::DisplayList(_) => Event::Displays,
                    Message::Ping(p) => {
                        let _ = self.send(&Message::Pong(lrc_proto::Pong { ts_ms: p.ts_ms }));
                        Event::Ping
                    }
                    Message::SessionEnded => Event::Ended,
                    other => Event::Other(other.msg_type()),
                };
                Ok(Some(ev))
            }
            // read timeout 到点：没有完整消息
            Err(e)
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                ) =>
            {
                Ok(None)
            }
            Ok(None) => Ok(None),
            Err(e) => Err(format!("读失败：{e}")),
        }
    }

    /// 收消息直到时长结束（收到满足条件的事件就提前返回）。
    fn collect(
        &mut self,
        duration: Duration,
        mut stop: impl FnMut(&Event) -> bool,
    ) -> Result<Vec<Event>, String> {
        let deadline = Instant::now() + duration;
        let mut out = Vec::new();
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Ok(out);
            }
            match self.next()? {
                Some(ev) => {
                    let stop_now = stop(&ev);
                    out.push(ev);
                    if stop_now {
                        return Ok(out);
                    }
                }
                None => continue,
            }
        }
    }
}

// ---------------------------------------------------------------- 断言框架

struct Checks {
    pass: u32,
    fail: u32,
}

impl Checks {
    fn new() -> Self {
        Self { pass: 0, fail: 0 }
    }

    fn check(&mut self, name: &str, ok: bool, detail: String) {
        if ok {
            self.pass += 1;
            println!("PASS {name} — {detail}");
        } else {
            self.fail += 1;
            println!("FAIL {name} — {detail}");
        }
    }

    fn summary(&self) -> i32 {
        println!("SUMMARY pass={} fail={}", self.pass, self.fail);
        if self.fail == 0 {
            0
        } else {
            1
        }
    }
}

fn approx(a: i32, b: i32, tol: i32) -> bool {
    (a - b).abs() <= tol
}

// ---------------------------------------------------------------- 主流程

fn main() {
    if let Err(e) = real_main() {
        eprintln!("window-probe: {e}");
        std::process::exit(1);
    }
}

fn real_main() -> Result<(), Box<dyn std::error::Error>> {
    let opts = parse_args()?;
    // 物理像素：否则窗口位置/尺寸会被 DPI 虚拟化，窗口枚举对不上
    #[cfg(windows)]
    lrc_capture::set_dpi_aware();
    let ready = spawn_test_window(opts.x, opts.y, opts.width, opts.height);
    ready
        .recv_timeout(Duration::from_secs(3))
        .map_err(|_| "测试窗口创建超时")?;
    std::thread::sleep(Duration::from_millis(300));

    // 测试会移动真实光标：记下原位置，结束时还原
    let saved_cursor = cursor_pos();

    let mut checks = Checks::new();
    let result = run_checks(&opts, &mut checks);
    if let Some((x, y)) = saved_cursor {
        move_cursor_absolute(x, y);
    }
    match result {
        Ok(()) => {}
        Err(e) => {
            checks.fail += 1;
            println!("FAIL 会话流程 — {e}");
        }
    }
    std::process::exit(checks.summary());
}

fn run_checks(opts: &Opts, checks: &mut Checks) -> Result<(), Box<dyn std::error::Error>> {
    // 密码模式握手：ClientHello → ServerHello → AuthRequest → AuthResult
    let mut conn = lrc_transport::Conn::connect(&opts.addr)?;
    let nonce_c = [0x42u8; 16];
    conn.send(
        &Message::ClientHello(ClientHello {
            version: PROTO_VERSION_V1,
            client_id: [9u8; 16],
            nonce_c,
        })
        .encode(),
    )?;
    let mut buf = Vec::with_capacity(256);
    let srv = match read_msg(&mut conn, &mut buf)? {
        Message::ServerHello(s) => s,
        other => return Err(format!("期待 ServerHello，收到 0x{:02x}", other.msg_type()).into()),
    };
    checks.check(
        "握手/ServerHello",
        srv.version == PROTO_VERSION_V1,
        format!(
            "协议 v{}，采集输出 {}x{}",
            srv.version, srv.width, srv.height
        ),
    );
    let mut mac_msg = [0u8; 32];
    mac_msg[..16].copy_from_slice(&nonce_c);
    mac_msg[16..].copy_from_slice(&srv.nonce_s);
    let mac = hmac_sha256(opts.password.as_bytes(), &mac_msg);
    conn.send(&Message::AuthRequest(AuthRequest { mac }).encode())?;
    match read_msg(&mut conn, &mut buf)? {
        Message::AuthResult(r) if r.ok => {}
        Message::AuthResult(r) => return Err(format!("认证失败 reason={}", r.reason).into()),
        other => return Err(format!("期待 AuthResult，收到 0x{:02x}", other.msg_type()).into()),
    }

    let (writer, reader) = conn.split()?;
    reader.set_read_timeout(Some(Duration::from_millis(200)))?;
    let mut client = Client {
        writer,
        reader,
        buf: Vec::with_capacity(256 * 1024),
    };

    match opts.mode {
        Mode::Legacy => check_legacy(&mut client, checks)?,
        Mode::Caps => check_caps(&mut client, opts, srv.width, srv.height, checks)?,
    }
    Ok(())
}

fn read_msg(
    conn: &mut lrc_transport::Conn,
    buf: &mut Vec<u8>,
) -> Result<Message<'static>, Box<dyn std::error::Error>> {
    // 握手阶段只要几条小消息：把 payload 拷出来转成 'static，省得处理借用。
    match conn.recv(buf)? {
        Some(_) => {}
        None => return Err("对端在握手阶段关闭".into()),
    }
    let owned = buf.clone();
    let leaked: &'static [u8] = Box::leak(owned.into_boxed_slice());
    Ok(Message::decode(leaked)?)
}

// ---------------------------------------------------------------- 新客户端：caps + 窗口全链路

fn check_caps(
    client: &mut Client,
    opts: &Opts,
    display_w: u32,
    display_h: u32,
    checks: &mut Checks,
) -> Result<(), Box<dyn std::error::Error>> {
    // 1) 发 ClientCaps：窗口 + 多屏 + 键盘 + 帧率提示；不含视频/音频（模拟移动端）
    let our_caps = Caps {
        features: feature_bits::WINDOW_MODE
            | feature_bits::MULTI_DISPLAY
            | feature_bits::KEYBOARD
            | feature_bits::IME
            | feature_bits::FRAME_RATE_HINT,
        max_fps: 60,
        max_block_size: 128,
        codec_mask: lrc_proto::codec_bits::BLOCKS,
        audio_mask: 0,
    };
    client.send(&Message::ClientCaps(our_caps))?;
    client.send(&Message::FrameRate(lrc_proto::FrameRate { fps: 60 }))?;

    // 2) 等 HostCaps + WindowList（C1：鉴权后 1 秒内）
    let events = client.collect(Duration::from_secs(2), |ev| {
        matches!(ev, Event::WindowList(_))
    })?;
    let host_caps = events.iter().find_map(|e| match e {
        Event::HostCaps(c) => Some(*c),
        _ => None,
    });
    checks.check(
        "caps/HostCaps 回应",
        host_caps.is_some(),
        match host_caps {
            Some(c) => format!(
                "features=0x{:x}（窗口={} 多屏={} 视频={} 音频={}）",
                c.features,
                c.supports(feature_bits::WINDOW_MODE),
                c.supports(feature_bits::MULTI_DISPLAY),
                c.supports(feature_bits::VIDEO_H264) || c.supports(feature_bits::VIDEO_HEVC),
                c.supports(feature_bits::AUDIO_OPUS)
            ),
            None => "没收到 HostCaps".to_string(),
        },
    );
    checks.check(
        "caps/老客户端不再需要 --video off",
        events
            .iter()
            .all(|e| !matches!(e, Event::VideoAu | Event::Audio)),
        "未声明视频/音频能力 → 未收到 VideoAu/AudioFrame".to_string(),
    );
    let window_list = events.iter().find_map(|e| match e {
        Event::WindowList(list) => Some(list.clone()),
        _ => None,
    });
    let Some(list) = window_list else {
        checks.check("C1/WindowList", false, "1 秒内没收到 WindowList".into());
        return Ok(());
    };
    checks.check(
        "C1/WindowList",
        !list.is_empty(),
        format!("收到 {} 个可投送窗口", list.len()),
    );

    // 3) 找到探针自己的窗口（标题匹配）
    let target = list.iter().find(|w| w.6.contains(PROBE_TITLE)).cloned();
    let Some((id, wx, wy, ww, wh, _flags, title)) = target else {
        checks.check(
            "窗口枚举/包含探针窗口",
            false,
            format!(
                "列表里没有 {PROBE_TITLE}；实际：{:?}",
                list.iter().map(|w| &w.6).collect::<Vec<_>>()
            ),
        );
        return Ok(());
    };
    checks.check(
        "窗口枚举/包含探针窗口",
        approx(wx, opts.x, 24) && approx(wy, opts.y, 24),
        format!(
            "id={id} 标题={title:?} 矩形={ww}x{wh}+{wx}+{wy}（期望约 {}x{}+{}+{}）",
            opts.width, opts.height, opts.x, opts.y
        ),
    );

    // 4) SelectWindow → CaptureRect → FULL（C2）
    client.send(&Message::SelectWindow(lrc_proto::SelectWindow { id }))?;
    // 先等 CaptureRect（期间可能还有桌面模式的块帧，吃下来即可）
    let events = client.collect(Duration::from_secs(3), |ev| {
        matches!(ev, Event::CaptureRect(_))
    })?;
    let capture_rect = events.iter().find_map(|e| match e {
        Event::CaptureRect(r) => Some(*r),
        _ => None,
    });
    let Some(rect) = capture_rect else {
        checks.check(
            "C2/CaptureRect",
            false,
            format!(
                "3 秒内没收到 CaptureRect（期间收到 {} 条消息）",
                events.len()
            ),
        );
        return Ok(());
    };
    // CaptureRect 之后必须紧跟一帧 FULL（C2）；这里继续收，直到 FULL 或超时
    let full_events = client.collect(Duration::from_secs(3), |ev| {
        matches!(ev, Event::FullFrame { .. })
    })?;
    checks.check(
        "C2/CaptureRect",
        rect.reason == capture_reason::SWITCH,
        format!(
            "reason={}（期望切换=0）{}x{}+{}+{}",
            rect.reason, rect.width, rect.height, rect.origin_x, rect.origin_y
        ),
    );
    checks.check(
        "C2/CaptureRect 几何",
        approx(rect.origin_x, wx, 4) && approx(rect.origin_y, wy, 4),
        format!(
            "CaptureRect origin=({}, {}) vs WindowList ({wx}, {wy})",
            rect.origin_x, rect.origin_y
        ),
    );
    checks.check(
        "C2/CaptureRect 后紧跟 FULL",
        full_events
            .iter()
            .any(|e| matches!(e, Event::FullFrame { .. })),
        format!(
            "CaptureRect 之后收到 {} 条消息，其中含 FULL 帧",
            full_events.len()
        ),
    );
    // FULL 帧的网格必须覆盖新视口（C3：块坐标以视口左上角为原点）
    if let Some(Event::FullFrame {
        blocks_x,
        blocks_y,
        block_size,
    }) = full_events
        .iter()
        .find(|e| matches!(e, Event::FullFrame { .. }))
    {
        let px_w = u32::from(*blocks_x) * u32::from(*block_size);
        let px_h = u32::from(*blocks_y) * u32::from(*block_size);
        checks.check(
            "C3/FULL 帧网格覆盖视口",
            px_w >= rect.width
                && px_h >= rect.height
                && px_w < rect.width + 64
                && px_h < rect.height + 64,
            format!(
                "网格 {}x{} 块 × {}px = {px_w}x{px_h}，视口 {}x{}",
                blocks_x, blocks_y, block_size, rect.width, rect.height
            ),
        );
    }

    // 5) C4：输入是视口局部坐标，被控端注入前加 origin；回传的 CursorPos 应回到同一局部坐标。
    //    注意会话开始时被控端会先推一条"初始光标位置"，所以要持续发输入直到收到的
    //    CursorPos 落在期望的本地坐标上（而不是拿第一条当结果）。
    let local = (50, 40);
    let mut cursor: Option<CursorPos> = None;
    let deadline = Instant::now() + Duration::from_secs(3);
    while Instant::now() < deadline {
        client.send(&Message::Input(lrc_proto::InputEvent::MouseMove {
            x: local.0,
            y: local.1,
        }))?;
        let events = client.collect(Duration::from_millis(300), |_| false)?;
        if let Some(p) = events.iter().find_map(|e| match e {
            Event::Cursor(p) => Some(*p),
            _ => None,
        }) {
            cursor = Some(p);
            if p.visible && approx(i32::from(p.x), local.0, 6) && approx(i32::from(p.y), local.1, 6)
            {
                break;
            }
        }
    }
    checks.check(
        "C4/输入 origin 偏移",
        cursor.is_some(),
        format!("收到 CursorPos：{cursor:?}"),
    );
    if let Some(pos) = cursor {
        // visible 由系统光标是否显示决定（可能被其它窗口隐藏），只作诊断；
        // C4 的契约是坐标：本地坐标 + origin 必须落回原本地坐标。
        checks.check(
            "C4/光标落在视口本地坐标",
            approx(i32::from(pos.x), local.0, 6) && approx(i32::from(pos.y), local.1, 6),
            format!(
                "CursorPos=({}, {}) visible={}，期望约 ({}, {})；若被控端漏加 origin 会是约 ({}, {})",
                pos.x,
                pos.y,
                pos.visible,
                local.0,
                local.1,
                local.0 + rect.origin_x,
                local.1 + rect.origin_y
            ),
        );
    }

    // 6) 刷新列表哨兵
    client.send(&Message::SelectWindow(lrc_proto::SelectWindow {
        id: WINDOW_REFRESH,
    }))?;
    let events = client.collect(Duration::from_secs(2), |ev| {
        matches!(ev, Event::WindowList(_))
    })?;
    checks.check(
        "刷新列表哨兵",
        events.iter().any(|e| matches!(e, Event::WindowList(_))),
        "SELECT_WINDOW(0xFFFFFFFF) → WindowList".into(),
    );

    // 7) 未知 id：回列表、保持当前视口（不应有 CaptureRect）
    client.send(&Message::SelectWindow(lrc_proto::SelectWindow {
        id: id.wrapping_add(0x1000) | 0x8000_0000,
    }))?;
    let events = client.collect(Duration::from_millis(900), |_| false)?;
    checks.check(
        "未知 id → 刷新列表且视口不变",
        events.iter().any(|e| matches!(e, Event::WindowList(_)))
            && !events.iter().any(|e| matches!(e, Event::CaptureRect(_))),
        format!("收到 {} 条消息", events.len()),
    );

    // 8) 回桌面：CaptureRect(reason=DESKTOP) + FULL（C2）
    client.send(&Message::SelectWindow(lrc_proto::SelectWindow {
        id: WINDOW_DESKTOP,
    }))?;
    let events = client.collect(Duration::from_secs(3), |ev| {
        matches!(ev, Event::FullFrame { .. })
    })?;
    let desktop_rect = events.iter().find_map(|e| match e {
        Event::CaptureRect(r) => Some(*r),
        _ => None,
    });
    checks.check(
        "回桌面/CaptureRect",
        desktop_rect
            .map(|r| {
                r.reason == capture_reason::DESKTOP && r.width == display_w && r.height == display_h
            })
            .unwrap_or(false),
        format!("{desktop_rect:?}（期望 {display_w}x{display_h} reason=DESKTOP）"),
    );
    checks.check(
        "回桌面/FULL 帧",
        events.iter().any(|e| matches!(e, Event::FullFrame { .. })),
        "CaptureRect 后紧跟 FULL".into(),
    );

    // 9) 拖动选中窗口：CaptureRect 节流 ≤10 次/秒（C6）
    //    这里只验证协议面：重新选中同一窗口 + 移动探针窗口位置后观察 CAPTURE_RECT 数量。
    client.send(&Message::SelectWindow(lrc_proto::SelectWindow { id }))?;
    let _ = client.collect(Duration::from_millis(600), |ev| {
        matches!(ev, Event::FullFrame { .. })
    })?;
    move_probe_window(opts.x + 40, opts.y + 30);
    let events = client.collect(Duration::from_secs(2), |_| false)?;
    let rects = events
        .iter()
        .filter(|e| matches!(e, Event::CaptureRect(_)))
        .count();
    checks.check(
        "C6/CaptureRect 节流 ≤10 次/秒",
        rects <= 20,
        format!("2 秒内 {rects} 条 CaptureRect"),
    );
    let moved = events.iter().find_map(|e| match e {
        Event::CaptureRect(r) => Some(*r),
        _ => None,
    });
    checks.check(
        "C6/窗口移动跟随",
        moved
            .map(|r| approx(r.origin_x, opts.x + 40, 24) && approx(r.origin_y, opts.y + 30, 24))
            .unwrap_or(false),
        format!(
            "移动后 CaptureRect={moved:?}（期望 origin≈{},{})",
            opts.x + 40,
            opts.y + 30
        ),
    );

    Ok(())
}

#[cfg(windows)]
fn cursor_pos() -> Option<(i32, i32)> {
    use windows::Win32::Foundation::POINT;
    use windows::Win32::UI::WindowsAndMessaging::GetCursorPos;
    let mut p = POINT::default();
    if unsafe { GetCursorPos(&mut p) }.is_ok() {
        Some((p.x, p.y))
    } else {
        None
    }
}

#[cfg(not(windows))]
fn cursor_pos() -> Option<(i32, i32)> {
    None
}

#[cfg(windows)]
fn move_cursor_absolute(x: i32, y: i32) {
    // 测试结束还原真实光标位置（SetCursorPos 直接用屏幕坐标）
    use windows::Win32::UI::WindowsAndMessaging::SetCursorPos;
    unsafe {
        let _ = SetCursorPos(x, y);
    }
}

#[cfg(not(windows))]
fn move_cursor_absolute(_x: i32, _y: i32) {}

#[cfg(windows)]
fn move_probe_window(x: i32, y: i32) {
    use windows::Win32::UI::WindowsAndMessaging::{
        FindWindowW, SetWindowPos, SWP_NOACTIVATE, SWP_NOSIZE, SWP_NOZORDER,
    };
    unsafe {
        if let Ok(hwnd) = FindWindowW(
            windows::core::w!("lrc_window_probe_class"),
            windows::core::w!("lrc-window-probe"),
        ) {
            // 只改位置、不改尺寸（没有 SWP_NOSIZE 时 cx=cy=0 会把窗口缩到最小）
            let _ = SetWindowPos(
                hwnd,
                None,
                x,
                y,
                0,
                0,
                SWP_NOACTIVATE | SWP_NOSIZE | SWP_NOZORDER,
            );
        }
    }
}

#[cfg(not(windows))]
fn move_probe_window(_x: i32, _y: i32) {}

// ---------------------------------------------------------------- 老客户端兼容

fn check_legacy(
    client: &mut Client,
    checks: &mut Checks,
) -> Result<(), Box<dyn std::error::Error>> {
    // 老客户端：不发 ClientCaps，直接要整帧
    client.send(&Message::RequestFull)?;
    client.send(&Message::Ping(Ping { ts_ms: 1 }))?;
    let events = client.collect(Duration::from_millis(1800), |_| false)?;
    let got_host_caps = events.iter().any(|e| matches!(e, Event::HostCaps(_)));
    let got_window_list = events.iter().any(|e| matches!(e, Event::WindowList(_)));
    let got_video = events
        .iter()
        .any(|e| matches!(e, Event::VideoAu | Event::Audio));
    let got_frames = events
        .iter()
        .any(|e| matches!(e, Event::FullFrame { .. } | Event::Frame));
    checks.check(
        "legacy/不主动发 HostCaps",
        !got_host_caps,
        "老客户端未声明能力 → 被控端不回 HostCaps".into(),
    );
    checks.check(
        "legacy/不发 WindowList",
        !got_window_list,
        "窗口模式未协商 → 不发 WindowList".into(),
    );
    checks.check(
        "legacy/不发视频音频",
        !got_video,
        "legacy 默认不支持视频/音频（CAPABILITIES.md §4）".into(),
    );
    checks.check(
        "legacy/块模式照常",
        got_frames,
        "RequestFull 后收到块模式帧".into(),
    );
    Ok(())
}
