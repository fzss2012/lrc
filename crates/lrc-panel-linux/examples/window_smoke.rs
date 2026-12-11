//! 最小窗口 smoke：开窗 → 画几块矩形/圆角/圆 → 打印事件 → 退出。
//!
//! 用法：
//!   DISPLAY=:1 XAUTHORITY=/run/user/1000/gdm/Xauthority \
//!     cargo run -p lrc-panel-linux --example window_smoke
//!
//! 环境变量 `LRC_SMOKE_SECS`（默认 15）限制最长运行时间；收到 WM_DELETE_WINDOW
//! 或 Esc 立即退出。正式面板的绘制在 panel.rs/text.rs，这里只做窗口冒烟。

#[cfg(target_os = "linux")]
use std::time::{Duration, Instant};

#[cfg(target_os = "linux")]
use lrc_panel_linux::draw::Color;
#[cfg(target_os = "linux")]
use lrc_panel_linux::window::{Event, Key, Window, WindowConfig};

#[cfg(target_os = "linux")]
fn main() -> Result<(), String> {
    let run_secs = std::env::var("LRC_SMOKE_SECS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(15u64);
    let mut window = Window::open(WindowConfig::new("lrc panel smoke", 640, 620))?;
    println!(
        "[smoke] logical={:?} scale={:.2} pid={}",
        window.logical_size(),
        window.scale(),
        std::process::id()
    );
    draw(&mut window)?;

    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(run_secs) {
        for event in window.poll_events(Duration::from_millis(16))? {
            println!("[ev] {event:?}");
            match event {
                Event::Expose | Event::Resize => draw(&mut window)?,
                Event::Close => {
                    println!("[smoke] WM_DELETE_WINDOW，退出");
                    return Ok(());
                }
                Event::KeyDown(kev) if kev.key == Key::Escape => {
                    println!("[smoke] Esc，退出");
                    return Ok(());
                }
                _ => {}
            }
        }
    }
    Ok(())
}

#[cfg(not(target_os = "linux"))]
fn main() {
    eprintln!("window_smoke 仅支持 Linux");
}

/// 画一屏测试图：底色 + 矩形 + 圆角 + 描边 + 圆 + 半透明 + alpha 掩码。
#[cfg(target_os = "linux")]
fn draw(window: &mut Window) -> Result<(), String> {
    {
        let mut canvas = window.canvas();
        canvas.clear(Color::hex(0x101820));
        canvas.fill_rect(20.0, 20.0, 600.0, 80.0, Color::hex(0x1e2a3a));
        canvas.fill_round_rect(20.0, 120.0, 200.0, 56.0, 12.0, Color::hex(0x2f81f7));
        canvas.stroke_round_rect(
            240.0,
            120.0,
            200.0,
            56.0,
            12.0,
            2.0,
            Color::hex(0x8b949e),
        );
        canvas.fill_circle(560.0, 148.0, 24.0, Color::hex(0x3fb950));
        canvas.fill_rect_alpha(20.0, 200.0, 600.0, 40.0, Color::hex(0xffffff), 0.25);
        // 8x8 alpha 渐变块：验证 blit_alpha（正式文字由 text.rs 负责）
        let alpha: Vec<u8> = (0..64).map(|i| (i * 4) as u8).collect();
        canvas.blit_alpha(20, 260, 8, 8, &alpha, Color::hex(0xe6edf3));
    }
    window.present()
}
