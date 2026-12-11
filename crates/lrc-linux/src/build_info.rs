//! 启动日志用的构建信息（build.rs 注入）。

/// 例：`lrc-host-linux 0.2.0-rc.1 commit=344208c2 state=dirty built=2026-12-11T21:30:00Z`。
pub fn startup_line(component: &str) -> String {
    format!(
        "{} {} commit={} state={} built={}",
        component,
        env!("CARGO_PKG_VERSION"),
        env!("LRC_GIT_COMMIT"),
        env!("LRC_GIT_DIRTY"),
        env!("LRC_BUILD_TIME")
    )
}

/// 输出到 log（与 env_logger 初始化后的日志同通道）。
pub fn log_startup(component: &str) {
    log::info!("{}", startup_line(component));
}
