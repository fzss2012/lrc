# ToDesk 桌面端静态调研与 LRC 验证

2026-12-25 · Linux amd64 与 Windows x64

**最直接的收益在静止桌面。** LRC 原先会按目标帧率从 X11 读回整屏，即便块哈希最终判定无需发送。加入 XDamage 后，在本机 1080p 虚拟桌面上，主机进程的静止 CPU 中位数从单核的 10.6% 降至 0.8%。同时修复了高延迟下补丁反复发送、Linux 客户端大补丁超时、v1 字节计数漂移和 Web 异步贴图丢块。保留现有 v1/v2 线格式。

## 样本与方法

从本地 `todesk-installers/` 的 32 个文件中抽取三份，SHA-256 均与目录内 `SHA256SUMS.txt` 一致。散列用于标识输入，未验证发行签名。未安装、启动或联网测试 ToDesk。

| 样本相对路径 | SHA-256 前 16 位 | 分析范围 |
|---|---|---|
| `linux/v5.2.4.0/todesk-v5.2.4.0-amd64.deb` | `c25419999601837b` | 与下一版对比文件布局和媒体库导入 |
| `linux/v5.2.5.0/todesk-v5.2.5.0-amd64.deb` | `4c3e81dec6c441ef` | 启动配置、三个入口、媒体库 |
| `windows/main/ToDesk_5.5.3.0.exe` | `e5980c9721b4da31` | NSIS 内 `app64.7z` 的主程序、媒体库、编解码探测程序 |

REA 的 `inspect_deb_package` 读到了 5.2.5.0 的控制信息，展开后的数据超过工具的 256 MiB 限额。两份 deb 用 `dpkg-deb -x` 解包，Windows 用 7-Zip 提取内层文件。对实际载荷使用 REA 的 `inspect_elf_dependencies`、`inspect_pe_imports`、`inspect_native_exports`、`inspect_file_strings` 和保留记录查询。下表给出本次证据 ID 的唯一前缀。完整 42 条记录在本地 `target/rea/todesk-2026-12-25.json`，随构建缓存清理，不进版本库。

## 框架和模块边界

| 观察 | 静态证据 | 可以得出的结论 |
|---|---|---|
| Linux 有独立的桌面、服务和会话程序 | `todesk.desktop` 启动 `ToDesk`，设置 `GDK_BACKEND=x11`。两版的 `todeskd.service` 均启动 `ToDesk_Service`，失败 3 秒后重启。三个 ELF 都声明 `libzrtc.so` 依赖。`ev_b0d946278962`、`ev_2cffde21481c`、`ev_bbf74ea652db` | 有原生多程序分工，未确认服务如何创建会话或分配权限 |
| Linux 主程序包含 GTK 3 和 Sciter，Windows 有 Sciter 资源 | Linux 导入 `gtk_application_new`、`gtk_drawing_area_new`，导出 `SciterAPI`，文件偏移 66811530 有 Reactor 脚本引用。Windows 主程序偏移 51368776 有 `sciter:master.css`。`ev_9bde410e2046`、`ev_e6ec25afb435`、`ev_2c2aa42564f5`、`ev_8132c76288ac` | 两端可见 Sciter 相关界面组件。无法仅凭资源判断所有页面的渲染引擎 |
| 跨平台媒体库提供相近的 C++ 接口 | `libzrtc.so` 和 `zrtc.dll` 均导出 `zuler::createDesktopSource`、`createCameraSource` 和 `CreateCodecSDKItf`。Windows 主程序从 `zrtc.dll` 导入 115 项，`codec_checker.exe` 从该库只导入 `checkOneCodec`。`ev_d2831edf9f73`、`ev_0059946c5046`、`ev_b2521d3f831a`、`ev_bc12a9a6300d` | 桌面源与编解码有共享库边界，Windows 有独立探测入口。未验证运行时硬编选择顺序 |
| Linux 采集、光标与硬编可独立识别 | 两个版本的媒体库都导入 `XDamageCreate/Subtract`、`XShmGetImage`、`XFixesGetCursorImage` 和 MFX 异步编解码接口。5.2.5.0 另见 VA-API、PipeWire 相关依赖或代码路径。`ev_c2ed6912ef27`、`ev_71259f730485`、`ev_5d7efdd01e3b`、`ev_6fe4891c5b0e` | 可借鉴事件提示、像素读回、光标分离。无法确认默认路径、重绘阈值或 Wayland 可用范围 |
| 两端均出现 WebRTC 代码路径 | Linux 可见 `screen_capturer_x11.cc`、`base_capturer_pipewire.cc`，Windows 有 DXGI/DirectX 采集标识并导入 D3D11 和 DXGI。两端均有 `goog_cc/delay_based_bwe.cc` 与已确认码率估计器路径。`ev_6fe4891c5b0e`、`ev_b735bd03c44b`、`ev_cfd976c1ca3c`、`ev_44ee6a710899`、`ev_dff9b51f8e04` | 有 WebRTC 组件参与构建的证据。具体传输协议、拥塞控制开关和调参值仍未知 |

## 对 LRC 的改动

**采集。** [X11Capturer](../crates/lrc-linux/src/capture.rs) 用 `NON_EMPTY` 合并重绘。清除累积区域后再读回，读回期间的新绘制会触发下一轮。静止时每隔约 250 ms 主动复核。监视范围是整个 X root，另一块屏幕也可能唤醒采集，发送仍按选定区域的块哈希决定。遇到不支持的合成环境可设 `LRC_NO_DAMAGE=1` 恢复逐帧读取。[Linux 主机](../crates/lrc-linux/src/bin/lrc-host-linux.rs) 的首帧、整帧请求、视频、锚点以及待确认补丁都走无条件采集。

**共享媒体层。** [DirtyTracker](../crates/lrc-media/src/patch.rs) 为每个块记录当前内容首次成功发出的帧号。相同内容再次发送时，原始确认仍然有效。再次变脏时保留最早积压时间，清除旧版本的确认依据。Linux 拒绝缺块的快照，Windows 静止重发借用 [DXGI 最新底图](../crates/lrc-capture/src/lib.rs)，避免使用 500 ms 前的缓存。两端共用 100 ms 重发节拍。[MediaReceiver::for_desktop](../crates/lrc-media/src/client/recv.rs) 根据发送速率下限 8 Mbps 为补丁与锚点计算传输预算，普通 P 帧保持原时限。这些策略依据 [LRC 实时媒体规范](../spec/REALTIME-MEDIA.md) 与本地实验制定，ToDesk 的实现细节未知。

**v1 与 Web。** Linux 主机和 [Web 解析器](../crates/lrc-web/web/lrc.js) 都按完整 payload 计数，避免每条消息产生 4 字节偏差。Linux 在 ACK 中断 2 秒后恢复依赖传输背压。[Web 画布](../crates/lrc-web/web/app.js) 按块淘汰过期 JPEG，后续增量若只更新 B 块，尚未解完的 A 块仍可画回。光标移动只擦除原矩形。

## 本机验证

所有性能数字来自 LRC。未对 ToDesk 跑性能基准。

| 场景 | 方法 | 观测结果 |
|---|---|---|
| 静止开销 | 同一 release 版 host，Xvfb 1920×1080、MIT-SHM、60 FPS 上限、视频关闭，回环 TCP 经 lrc-web 到 Chrome。首帧稳定后测 5 秒，按 `/proc/<pid>/stat` 的用户态和内核态 CPU 时间除以墙钟时间，单核为 100% | 关闭 XDamage 为 10.4%、11.4%、10.6%，开启为 0.8%、0.8%、1.0%。每次静止期间新增画面帧都是 0 |
| 唤醒与回退 | 两次全屏换色并检查 Canvas 像素，再写入 512×512 测试图。另用 Xvfb `-extension DAMAGE` 禁用扩展 | 六轮对照和额外的回退试验都能更新，每轮 64 块 JPEG、1530 块无损、0 解码错误 |
| 光标与整帧 | 独立 1280×960 Xvfb，`probe-client --wiggle --request-full-at 1 --seconds 4` | 初始与请求后共 2 个整帧、600 块。光标到达终点，静止后没有重复位置消息 |
| v2 大补丁与延迟反馈 | 两个独立 Xvfb，Linux 主机 1280×720、H.264 NVENC、TCP 回环，客户端至主机方向额外延迟 135 ms。单次更新 64 块共 255746 字节 | 接入共享接收配置前，在测试窗口内主机发了 14 次，客户端应用 0 次。修正后发出帧 2 和重发帧 3，确认 2 时清除全部 64 块。客户端 `v2_late=0`，后续无补丁流量 |

虚拟桌面和回环结果不能直接推算真实合成器、多屏持续动画或公网表现。Windows 只做了 GNU 目标交叉检查，未在 Windows 真机运行 DXGI。调研不涉及安装服务、修改系统权限或对接 ToDesk 网络。

### 复测命令

在仓库根目录执行。浏览器逻辑测试使用 Node 22.7 或更新版本。X11 用例只在独立 Xvfb 中运行。

```bash
cargo test --workspace --locked
cargo check --locked --workspace --all-targets
cargo check --locked --workspace --all-targets --target x86_64-pc-windows-gnu
cargo run --locked -p lrc-conformance -- verify --dir spec/vectors
node --test crates/lrc-web/tests/render.test.mjs
xvfb-run -a sh -c 'LRC_TEST_X11_DISPLAY="$DISPLAY" cargo test --locked -p lrc-linux --lib damage_idle -- --ignored'
LRC_NO_SHM=1 xvfb-run -a sh -c 'LRC_TEST_X11_DISPLAY="$DISPLAY" cargo test --locked -p lrc-linux --lib damage_idle -- --ignored'
```

工作区中的四个调试示例补了平台判断。Linux 可直接运行 `probe-client` 做整帧和光标检查。Win32 同机时钟测量、音频回环和真实窗口探针仍依赖 Windows。
