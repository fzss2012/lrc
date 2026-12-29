//! 独立密码走 /ws 到固定 TCP 被控端。账号模式走 /ws/account，
//! 网关负责目录授权与 WebRTC 信令，无法直连时接管 v1 UDP 会话。

mod account;
mod assets;
mod http;
mod local_ice;
mod managed;
mod proxy;
mod ws;

use std::io;
use std::net::{SocketAddr, TcpListener, TcpStream, ToSocketAddrs};
use std::process::ExitCode;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use crate::http::HttpError;

const VERSION: &str = env!("CARGO_PKG_VERSION");
const DEFAULT_HOST: &str = "127.0.0.1:7800";
const DEFAULT_LISTEN: &str = "127.0.0.1:8088";
const DEFAULT_TITLE: &str = "lrc Web 远程桌面";
const DEFAULT_MAX_SESSIONS: usize = 4;
const HOST_CONNECT_TIMEOUT: Duration = Duration::from_secs(4);
const CSP: &str = "default-src 'self'; img-src 'self' blob: data:; style-src 'self'; script-src 'self'; connect-src 'self' ws: wss:; base-uri 'none'; frame-ancestors 'none'";

const HELP: &str = "\
lrc-web — lrc Web 端远程桌面网关

用法:
  lrc-web --host <IP:PORT> [--listen <IP:PORT>] [--title <标题>] [--allow-origin <URL>]...

选项:
  --host <IP:PORT>       lrc-host 的 TCP 地址，默认 127.0.0.1:7800
  --directory <HTTPS>    账号目录地址，默认与桌面端一致
  --listen <IP:PORT>     Web 入口监听地址，默认 127.0.0.1:8088
  --title <TEXT>         浏览器页面标题，默认 “lrc Web 远程桌面”
  --allow-origin <URL>   额外允许的 WebSocket Origin（可重复）；默认只允许与 Host 同源
  --max-sessions <N>     同时进行的 WebSocket 会话上限（1..=64），默认 4
  -h, --help             显示本帮助

安全提示:
  默认只监听本机回环地址。远程访问请通过 SSH 隧道或 HTTPS 反向代理，不要直接把
  明文 HTTP 端口暴露到公网。账号登录仅允许回环或已配置的同源 HTTPS 入口。
";

#[derive(Clone)]
struct Config {
    host: String,
    directory: lrc_directory::DirectoryClient,
    listen: SocketAddr,
    title: String,
    allow_origins: Vec<String>,
    max_sessions: usize,
}

fn parse_args(argv: &[String]) -> Result<Option<Config>, String> {
    let mut host = DEFAULT_HOST.to_string();
    let mut directory = lrc_directory::DirectoryClient::default();
    let mut listen = DEFAULT_LISTEN.to_string();
    let mut title = DEFAULT_TITLE.to_string();
    let mut allow_origins = Vec::new();
    let mut max_sessions = DEFAULT_MAX_SESSIONS;
    let mut index = 0usize;
    while index < argv.len() {
        let arg = argv[index].as_str();
        let (name, inline) = match arg.split_once('=') {
            Some((name, value)) => (name, Some(value.to_string())),
            None => (arg, None),
        };
        let mut value = |name: &str| -> Result<String, String> {
            if let Some(inline) = inline.clone() {
                return Ok(inline);
            }
            index += 1;
            argv.get(index)
                .cloned()
                .ok_or_else(|| format!("{name} 缺少取值"))
        };
        match name {
            "-h" | "--help" => return Ok(None),
            "--host" => host = value("--host")?,
            "--directory" => {
                directory = lrc_directory::DirectoryClient::new(&value("--directory")?)
                    .map_err(|_| "--directory 需要 HTTPS 目录地址")?;
            }
            "--listen" => listen = value("--listen")?,
            "--title" => title = value("--title")?,
            "--allow-origin" => allow_origins.push(value("--allow-origin")?),
            "--max-sessions" => {
                let raw = value("--max-sessions")?;
                max_sessions = raw
                    .parse::<usize>()
                    .map_err(|_| format!("--max-sessions 需要整数，收到 {raw}"))?;
                if !(1..=64).contains(&max_sessions) {
                    return Err(format!("--max-sessions 应在 1..=64，收到 {max_sessions}"));
                }
            }
            other => return Err(format!("未知选项 {other}")),
        }
        index += 1;
    }
    if host.trim().is_empty() {
        return Err("--host 不能为空".to_string());
    }
    let listen = listen
        .parse::<SocketAddr>()
        .map_err(|_| format!("--listen 需要 IP:PORT，收到 {listen}"))?;
    if title.trim().is_empty() {
        title = DEFAULT_TITLE.to_string();
    }
    Ok(Some(Config {
        host,
        directory,
        listen,
        title,
        allow_origins,
        max_sessions,
    }))
}

fn main() -> ExitCode {
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info")).init();
    let argv: Vec<String> = std::env::args().skip(1).collect();
    let config = match parse_args(&argv) {
        Ok(Some(config)) => config,
        Ok(None) => {
            println!("{HELP}");
            return ExitCode::SUCCESS;
        }
        Err(error) => {
            eprintln!("lrc-web: {error}");
            eprintln!("使用 --help 查看用法");
            return ExitCode::from(2);
        }
    };
    match serve(config) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("lrc-web: {error}");
            ExitCode::from(1)
        }
    }
}

fn serve(config: Config) -> Result<(), String> {
    let listener = TcpListener::bind(config.listen)
        .map_err(|e| format!("绑定 Web 入口 {} 失败：{e}", config.listen))?;
    let local = listener.local_addr().unwrap_or(config.listen);
    log::info!(
        "lrc-web v{VERSION} 已启动：http://{local}/ → lrc-host {}",
        config.host
    );
    if !local.ip().is_loopback() {
        log::warn!("注意：Web 入口监听在非回环地址 {local}，请确认已用 HTTPS/访问控制保护");
    }
    let config = Arc::new(config);
    let active = Arc::new(AtomicUsize::new(0));
    for incoming in listener.incoming() {
        match incoming {
            Ok(stream) => {
                let _ = stream.set_nodelay(true);
                let config = Arc::clone(&config);
                let active = Arc::clone(&active);
                thread::spawn(move || {
                    if let Err(error) = handle_connection(stream, &config, &active) {
                        log::debug!("连接处理结束：{error}");
                    }
                });
            }
            Err(error) => {
                log::warn!("accept 失败：{error}");
                thread::sleep(Duration::from_millis(50));
            }
        }
    }
    Ok(())
}

fn handle_connection(
    mut stream: TcpStream,
    config: &Config,
    active: &AtomicUsize,
) -> io::Result<()> {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(10)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(10)));
    let request = match http::read_request(&mut stream) {
        Ok(request) => request,
        Err(HttpError::Closed) => return Ok(()),
        Err(HttpError::Io(error)) => return Err(error),
        Err(HttpError::BadRequest(reason)) => {
            return http::respond_text(
                &mut stream,
                400,
                "Bad Request",
                &format!("{reason}\n"),
                false,
            );
        }
        Err(HttpError::TooLarge) => {
            return http::respond_text(
                &mut stream,
                431,
                "Request Header Fields Too Large",
                "请求头过大\n",
                false,
            );
        }
    };
    let method = request.method.as_str();
    if method != "GET" && method != "HEAD" {
        return http::respond_text(
            &mut stream,
            405,
            "Method Not Allowed",
            "只支持 GET/HEAD\n",
            false,
        );
    }
    let head_only = method == "HEAD";
    let path = request.path().to_string();
    match path.as_str() {
        "/healthz" => http::respond_text(&mut stream, 200, "OK", "ok\n", head_only),
        "/api/info" => {
            let body = serde_json::json!({
                "title": config.title, "version": VERSION, "protocol": "lrc-v1-block",
                "accountEnabled": account_enabled(&request, config, stream.peer_addr()?),
                "rtcStun": config.directory.rtc_stun(),
                "rtcRetry": true,
            })
            .to_string();
            http::respond(
                &mut stream,
                200,
                "OK",
                "application/json; charset=utf-8",
                body.as_bytes(),
                &[],
                head_only,
            )
        }
        "/ws" | "/ws/account" => {
            if method != "GET" {
                return http::respond_text(
                    &mut stream,
                    405,
                    "Method Not Allowed",
                    "WebSocket 只支持 GET\n",
                    false,
                );
            }
            handle_websocket(stream, request, config, active)
        }
        _ => {
            if let Some(asset) = assets::get(&path) {
                http::respond(
                    &mut stream,
                    200,
                    "OK",
                    asset.content_type,
                    asset.body,
                    &[("Content-Security-Policy", CSP)],
                    head_only,
                )
            } else {
                http::respond_text(&mut stream, 404, "Not Found", "未找到\n", head_only)
            }
        }
    }
}

fn handle_websocket(
    mut stream: TcpStream,
    request: http::Request,
    config: &Config,
    active: &AtomicUsize,
) -> io::Result<()> {
    let key = match ws::validate_upgrade(&request) {
        Ok(key) => key,
        Err(reason) => {
            return http::respond_text(
                &mut stream,
                400,
                "Bad Request",
                &format!("{reason}\n"),
                false,
            );
        }
    };
    if !http::origin_allowed(&request, &config.allow_origins) {
        log::warn!("拒绝跨源 WebSocket：Origin={:?}", request.header("origin"));
        return http::respond_text(
            &mut stream,
            403,
            "Forbidden",
            "不允许的 WebSocket Origin\n",
            false,
        );
    }
    let Some(_session) = SessionSlot::acquire(active, config.max_sessions) else {
        return http::respond_text(
            &mut stream,
            503,
            "Service Unavailable",
            "Web 会话数已达上限，请稍后再试\n",
            false,
        );
    };
    if request.path() == "/ws/account" {
        if !account_enabled(&request, config, stream.peer_addr()?)
            || !same_origin(&request, &config.allow_origins)
        {
            return http::respond_text(
                &mut stream,
                403,
                "Forbidden",
                "需要可信的同源账号入口",
                false,
            );
        }
        ws::write_handshake(&mut stream, &key)?;
        return account::serve(stream, request.leftover, &config.directory);
    }
    let tcp = match connect_host(&config.host) {
        Ok(tcp) => tcp,
        Err(error) => {
            log::warn!("连接 lrc-host {} 失败：{error}", config.host);
            return http::respond_text(
                &mut stream,
                502,
                "Bad Gateway",
                "无法连接 lrc-host，请确认被控端已启动\n",
                false,
            );
        }
    };
    ws::write_handshake(&mut stream, &key)?;
    let _ = stream.set_read_timeout(None);
    let _ = stream.set_write_timeout(None);
    let reader_stream = stream.try_clone()?;
    let ws_writer = ws::Writer::new(stream);
    let ws_reader = ws::Reader::new(reader_stream, request.leftover);
    log::info!("Web 会话已连接（活跃 {}）", active.load(Ordering::Relaxed));
    let result = proxy::bridge(tcp, ws_reader, ws_writer);
    log::info!("Web 会话结束");
    result
}

struct SessionSlot<'a> {
    active: &'a AtomicUsize,
}

impl<'a> SessionSlot<'a> {
    fn acquire(active: &'a AtomicUsize, max: usize) -> Option<Self> {
        loop {
            let current = active.load(Ordering::Relaxed);
            if current >= max {
                return None;
            }
            if active
                .compare_exchange(current, current + 1, Ordering::AcqRel, Ordering::Relaxed)
                .is_ok()
            {
                return Some(Self { active });
            }
        }
    }
}

impl Drop for SessionSlot<'_> {
    fn drop(&mut self) {
        self.active.fetch_sub(1, Ordering::AcqRel);
    }
}

fn connect_host(host: &str) -> io::Result<TcpStream> {
    let addrs: Vec<SocketAddr> = host.to_socket_addrs()?.collect();
    if addrs.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!("{host} 解析不到地址"),
        ));
    }
    let per = (HOST_CONNECT_TIMEOUT / addrs.len() as u32).max(Duration::from_millis(500));
    let mut last = None;
    for addr in addrs {
        match TcpStream::connect_timeout(&addr, per) {
            Ok(stream) => {
                let _ = stream.set_nodelay(true);
                return Ok(stream);
            }
            Err(error) => last = Some(error),
        }
    }
    Err(last.unwrap_or_else(|| io::Error::new(io::ErrorKind::TimedOut, "连接超时")))
}

// 账号登录需要经过网关提交到 HTTPS 目录。拒绝公开明文入口和跨源请求，
// 也不信任任意转发头。反向代理须保留 Host 并在服务端明确列出 HTTPS 来源。
fn local_authority(value: &str) -> bool {
    if let Ok(addr) = value.parse::<SocketAddr>() {
        return addr.ip().is_loopback();
    }
    matches!(value, "127.0.0.1" | "localhost" | "[::1]")
        || value
            .strip_prefix("localhost:")
            .is_some_and(|p| p.parse::<u16>().is_ok())
}

fn trusted_https(host: &str, origins: &[String]) -> bool {
    let expected = format!("https://{host}");
    origins
        .iter()
        .any(|url| url.trim_end_matches('/').eq_ignore_ascii_case(&expected))
}

fn account_enabled(request: &http::Request, config: &Config, peer: SocketAddr) -> bool {
    let Some(host) = request.header("host") else {
        return false;
    };
    (peer.ip().is_loopback() && local_authority(&host.to_ascii_lowercase()))
        || trusted_https(host, &config.allow_origins)
}

fn same_origin(request: &http::Request, origins: &[String]) -> bool {
    let (Some(host), Some(origin)) = (request.header("host"), request.header("origin")) else {
        return false;
    };
    if request
        .headers
        .iter()
        .filter(|(k, _)| k.eq_ignore_ascii_case("host") || k.eq_ignore_ascii_case("origin"))
        .count()
        != 2
    {
        return false;
    }
    origin.eq_ignore_ascii_case(&format!("https://{host}"))
        || (local_authority(&host.to_ascii_lowercase())
            && !trusted_https(host, origins)
            && origin.eq_ignore_ascii_case(&format!("http://{host}")))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| (*s).to_string()).collect()
    }

    #[test]
    fn parses_defaults_and_overrides() {
        let config = parse_args(&args(&[])).expect("parse").expect("config");
        assert_eq!(config.host, DEFAULT_HOST);
        assert_eq!(config.listen, DEFAULT_LISTEN.parse().unwrap());
        assert_eq!(config.max_sessions, DEFAULT_MAX_SESSIONS);
        let config = parse_args(&args(&[
            "--host=10.0.0.2:7800",
            "--listen",
            "127.0.0.1:9000",
            "--title",
            "我的电脑",
            "--allow-origin",
            "https://web.example",
            "--max-sessions",
            "2",
        ]))
        .expect("parse")
        .expect("config");
        assert_eq!(config.host, "10.0.0.2:7800");
        assert_eq!(config.listen, "127.0.0.1:9000".parse().unwrap());
        assert_eq!(config.title, "我的电脑");
        assert_eq!(
            config.allow_origins,
            vec!["https://web.example".to_string()]
        );
        assert_eq!(config.max_sessions, 2);
    }

    #[test]
    fn rejects_bad_values() {
        assert!(parse_args(&args(&["--listen", "not-an-addr"])).is_err());
        assert!(parse_args(&args(&["--max-sessions", "0"])).is_err());
        assert!(parse_args(&args(&["--unknown"])).is_err());
        assert!(parse_args(&args(&["--host"])).is_err());
        assert!(parse_args(&args(&["--help"])).expect("help").is_none());
    }

    #[test]
    fn account_requires_trusted_same_origin() {
        let cfg = parse_args(&args(&["--allow-origin", "https://remote.example"]))
            .unwrap()
            .unwrap();
        let accepted = |host: &str, origin: &str, ip: &str| {
            let raw =
                format!("GET /ws/account HTTP/1.1\r\nHost: {host}\r\nOrigin: {origin}\r\n\r\n");
            let req = http::parse_head(raw.as_bytes(), vec![]).unwrap();
            account_enabled(&req, &cfg, ip.parse().unwrap())
                && same_origin(&req, &cfg.allow_origins)
        };
        assert!(accepted(
            "127.0.0.1:8088",
            "http://127.0.0.1:8088",
            "127.0.0.1:1"
        ));
        assert!(accepted("[::1]:8088", "http://[::1]:8088", "[::1]:1"));
        assert!(accepted(
            "remote.example",
            "https://remote.example",
            "127.0.0.1:1"
        ));
        assert!(!accepted(
            "remote.example",
            "http://remote.example",
            "127.0.0.1:1"
        ));
        assert!(!accepted(
            "unknown.example",
            "https://unknown.example",
            "127.0.0.1:1"
        ));
        assert!(!accepted(
            "localhost:8088",
            "http://localhost:8088",
            "10.0.0.1:1"
        ));
        assert!(!accepted(
            "localhost:8088",
            "https://remote.example",
            "127.0.0.1:1"
        ));
        assert!(!accepted("localhost:8088", "null", "127.0.0.1:1"));
        assert!(parse_args(&args(&["--directory", "http://directory.example"])).is_err());
    }
}
