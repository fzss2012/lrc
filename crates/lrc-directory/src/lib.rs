//! Blocking client for the personal device directory. Credentials only enter TLS request bodies.
use std::fmt;

#[cfg(windows)]
mod winhttp;

pub const DEFAULT_ENDPOINT: &str = env!("LRC_DIRECTORY_ENDPOINT");
pub const DEFAULT_SIGNAL: &str = env!("LRC_SIGNAL_ENDPOINT");

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DirectoryError {
    Unauthorized,
    Unavailable,
    Rejected(String),
}

impl fmt::Display for DirectoryError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unauthorized => f.write_str("账号或密码错误，或本机登录已失效"),
            Self::Unavailable => f.write_str("暂时无法连接账号服务"),
            Self::Rejected(message) => f.write_str(message),
        }
    }
}
impl std::error::Error for DirectoryError {}
type Result<T> = std::result::Result<T, DirectoryError>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GatewayFallback {
    Draining,
    LocalTcp,
    Udp,
}

pub struct RtcAnswer {
    pub sdp: String,
    pub legacy_helper: bool,
}

impl RtcAnswer {
    fn decode(value: String) -> Result<Self> {
        // Older directories always reply with plain SDP.
        if value.starts_with("rtc\t") {
            let [_, mode, sdp] = row(&value)?;
            if !matches!(mode.as_str(), "legacy" | "browser-first" | "unanswered") {
                return Err(DirectoryError::Unavailable);
            }
            return Ok(Self {
                sdp,
                legacy_helper: mode == "legacy",
            });
        }
        Ok(Self {
            sdp: value,
            legacy_helper: false,
        })
    }
}

#[derive(Clone)]
pub struct Login {
    pub token: String,
    pub room: u32,
}

#[derive(Clone, Default)]
pub struct Report {
    pub allow: bool,
    pub ready: bool,
    pub tcp: Option<String>,
    pub tunnel: Option<String>,
    pub active_session: Option<String>,
    pub active_path: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DeviceStatus {
    Available,
    Preparing,
    Disabled,
    Busy,
    Offline,
}

impl DeviceStatus {
    fn as_str(self) -> &'static str {
        match self {
            Self::Available => "available",
            Self::Preparing => "preparing",
            Self::Disabled => "disabled",
            Self::Busy => "busy",
            Self::Offline => "offline",
        }
    }
    fn parse(value: &str) -> Result<Self> {
        match value {
            "available" => Ok(Self::Available),
            "preparing" => Ok(Self::Preparing),
            "disabled" => Ok(Self::Disabled),
            "busy" => Ok(Self::Busy),
            "offline" => Ok(Self::Offline),
            _ => Err(DirectoryError::Unavailable),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Device {
    pub id: String,
    pub name: String,
    pub status: DeviceStatus,
    pub last_seen: u64,
    pub room: u32,
}

/// The gateway reserves this exact ID format for controller-only Web logins.
pub fn is_web_controller(id: &str) -> bool {
    id.strip_prefix("web-")
        .is_some_and(|s| s.len() == 32 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')))
}

pub fn display_name(id: &str, name: &str, devices: &[Device]) -> String {
    let mut others = devices
        .iter()
        .filter(|d| d.name == name && d.id != id)
        .peekable();
    if others.peek().is_none() {
        return name.into();
    }
    // Use the shortest unambiguous suffix (at least six characters). Device IDs
    // are ASCII, but char iteration also handles names/IDs from older caches.
    let reversed: Vec<char> = id.chars().rev().collect();
    let common = others
        .map(|d| {
            d.id.chars()
                .rev()
                .zip(reversed.iter())
                .take_while(|(a, b)| a == *b)
                .count()
        })
        .max()
        .unwrap_or(0);
    let suffix: String = reversed.iter().take((common + 1).max(6)).rev().collect();
    format!("{name} · {suffix}")
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Session {
    pub id: String,
    pub controller_id: String,
    pub target_id: String,
    pub phase: String,
    pub path: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Snapshot {
    pub updated_at: u64,
    pub devices: Vec<Device>,
    pub sessions: Vec<Session>,
}

#[derive(Clone)]
pub struct Grant {
    pub id: String,
    pub secret: String,
    pub controller_id: String,
    pub target_id: String,
    pub target_name: String,
    pub signal: String,
    pub room: u32,
    pub tcp: Option<String>,
    pub tunnel: Option<String>,
    pub ttl_secs: u64,
}

fn escape(value: &str) -> String {
    use std::fmt::Write;
    let mut out = String::new();
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || b"-_.~".contains(&byte) {
            out.push(byte as char);
        } else {
            write!(&mut out, "%{byte:02X}").unwrap();
        }
    }
    out
}

fn unescape(value: &str) -> Result<String> {
    let mut bytes = value.bytes();
    let mut out = Vec::new();
    while let Some(b) = bytes.next() {
        if b == b'%' {
            let mut digit = || {
                bytes
                    .next()
                    .and_then(|b| (b as char).to_digit(16))
                    .ok_or(DirectoryError::Unavailable)
            };
            out.push((digit()? * 16 + digit()?) as u8);
        } else {
            out.push(b);
        }
    }
    String::from_utf8(out).map_err(|_| DirectoryError::Unavailable)
}

fn encode_row(fields: &[&str]) -> String {
    fields
        .iter()
        .map(|s| escape(s))
        .collect::<Vec<_>>()
        .join("\t")
}

fn row<const N: usize>(line: &str) -> Result<[String; N]> {
    line.split('\t')
        .map(unescape)
        .collect::<Result<Vec<_>>>()?
        .try_into()
        .map_err(|_| DirectoryError::Unavailable)
}

fn number<T: std::str::FromStr>(s: &str) -> Result<T> {
    s.parse().map_err(|_| DirectoryError::Unavailable)
}

impl Snapshot {
    pub fn encode(&self) -> String {
        let mut lines = vec![format!("snapshot\t{}", self.updated_at)];
        for d in &self.devices {
            lines.push(encode_row(&[
                "device",
                &d.id,
                &d.name,
                d.status.as_str(),
                &d.last_seen.to_string(),
                &d.room.to_string(),
            ]));
        }
        for s in &self.sessions {
            lines.push(encode_row(&[
                "session",
                &s.id,
                &s.controller_id,
                &s.target_id,
                &s.phase,
                &s.path,
            ]));
        }
        lines.join("\n")
    }
    pub fn decode(value: &str) -> Result<Self> {
        let mut lines = value.lines();
        let [tag, timestamp] = row(lines.next().ok_or(DirectoryError::Unavailable)?)?;
        if tag != "snapshot" {
            return Err(DirectoryError::Unavailable);
        }
        let mut result = Self {
            updated_at: number(&timestamp)?,
            ..Self::default()
        };
        for line in lines {
            let [tag, id, a, b, c, d] = row(line)?;
            match tag.as_str() {
                // Older directories and local caches included browsers as computers.
                "device" if is_web_controller(&id) => continue,
                "device" => result.devices.push(Device {
                    id,
                    name: a,
                    status: DeviceStatus::parse(&b)?,
                    last_seen: number(&c)?,
                    room: number(&d)?,
                }),
                "session" => result.sessions.push(Session {
                    id,
                    controller_id: a,
                    target_id: b,
                    phase: c,
                    path: d,
                }),
                _ => return Err(DirectoryError::Unavailable),
            }
        }
        Ok(result)
    }
}

impl Grant {
    fn decode(value: &str) -> Result<Self> {
        let [id, secret, controller_id, target_id, target_name, signal, room, tcp, tunnel, ttl] =
            row(value.trim_end_matches(['\n', '\r']))?;
        Ok(Self {
            id,
            secret,
            controller_id,
            target_id,
            target_name,
            signal,
            room: number(&room)?,
            tcp: (!tcp.is_empty()).then_some(tcp),
            tunnel: (!tunnel.is_empty()).then_some(tunnel),
            ttl_secs: number(&ttl)?,
        })
    }
}

#[derive(Clone)]
pub struct DirectoryClient {
    endpoint: String,
}

impl Default for DirectoryClient {
    fn default() -> Self {
        Self {
            endpoint: DEFAULT_ENDPOINT.to_string(),
        }
    }
}

impl DirectoryClient {
    /// Custom directories must not publish client addresses to the release STUN service.
    pub fn rtc_stun(&self) -> String {
        if self.endpoint == DEFAULT_ENDPOINT {
            format!("stun:{DEFAULT_SIGNAL}")
        } else {
            String::new()
        }
    }

    pub fn new(endpoint: &str) -> Result<Self> {
        let authority = endpoint
            .strip_prefix("https://")
            .ok_or(DirectoryError::Unavailable)?;
        if authority.is_empty()
            || authority.contains(['/', '?', '#', '@', '\\'])
            || !authority.is_ascii()
        {
            return Err(DirectoryError::Unavailable);
        }
        Ok(Self {
            endpoint: endpoint.into(),
        })
    }

    fn request(&self, action: &str, fields: &[(&str, &str)]) -> Result<String> {
        let body = fields
            .iter()
            .map(|(k, v)| format!("{k}={}", escape(v)))
            .collect::<Vec<_>>()
            .join("&");
        #[cfg(windows)]
        let (status, response) = winhttp::post(&self.endpoint, action, body.as_bytes())?;
        #[cfg(not(windows))]
        let (status, response) = curl_post(&self.endpoint, action, body.as_bytes())?;
        match status {
            200 => Ok(response),
            401 => Err(DirectoryError::Unauthorized),
            400 | 403 | 404 | 409 | 410 => {
                Err(DirectoryError::Rejected(response.trim().to_string()))
            }
            _ => Err(DirectoryError::Unavailable),
        }
    }

    pub fn login(
        &self,
        account: &str,
        password: &str,
        device_id: &str,
        name: &str,
    ) -> Result<Login> {
        let reply = self.request(
            "login",
            &[
                ("account", account),
                ("password", password),
                ("device_id", device_id),
                ("name", name),
            ],
        )?;
        let [token, room] = row(reply.trim_end())?;
        Ok(Login {
            token,
            room: number(&room)?,
        })
    }
    pub fn heartbeat(&self, token: &str, report: &Report) -> Result<Snapshot> {
        Snapshot::decode(&self.request(
            "heartbeat",
            &[
                ("token", token),
                ("allow", if report.allow { "1" } else { "0" }),
                ("ready", if report.ready { "1" } else { "0" }),
                ("tcp", report.tcp.as_deref().unwrap_or("")),
                ("tunnel", report.tunnel.as_deref().unwrap_or("")),
                (
                    "active_session",
                    report.active_session.as_deref().unwrap_or(""),
                ),
                ("active_path", report.active_path.as_deref().unwrap_or("")),
            ],
        )?)
    }
    pub fn rename(&self, token: &str, name: &str) -> Result<()> {
        self.request("rename", &[("token", token), ("name", name)])
            .map(drop)
    }
    pub fn allocate(&self, token: &str, target_id: &str) -> Result<Grant> {
        Grant::decode(&self.request("allocate", &[("token", token), ("target", target_id)])?)
    }
    pub fn rtc_offer(
        &self,
        token: &str,
        session_id: &str,
        offer: &str,
        retry: bool,
    ) -> Result<RtcAnswer> {
        let mut fields = vec![("token", token), ("session", session_id), ("offer", offer)];
        if retry {
            fields.push(("retry", "1"));
            fields.push(("describe", "1"));
        }
        RtcAnswer::decode(self.request("rtcoffer", &fields)?)
    }
    /// A directory without loopback support returns an empty UDP confirmation.
    pub fn rtc_fallback(
        &self,
        token: &str,
        session_id: &str,
        local: bool,
    ) -> Result<GatewayFallback> {
        let mut fields = vec![("token", token), ("session", session_id)];
        if local {
            fields.push(("local", "1"));
        }
        match self.request("rtcfallback", &fields)?.as_str() {
            "draining" => Ok(GatewayFallback::Draining),
            "local_tcp" if local => Ok(GatewayFallback::LocalTcp),
            "" => Ok(GatewayFallback::Udp),
            _ => Err(DirectoryError::Unavailable),
        }
    }
    pub fn incoming(&self, token: &str, session_id: &str) -> Result<Grant> {
        Grant::decode(&self.request("incoming", &[("token", token), ("session", session_id)])?)
    }
    pub fn active(&self, token: &str, session_id: &str, path: &str) -> Result<()> {
        self.request(
            "active",
            &[("token", token), ("session", session_id), ("path", path)],
        )
        .map(drop)
    }
    pub fn disconnected(&self, token: &str, session_id: &str) -> Result<()> {
        self.request("disconnected", &[("token", token), ("session", session_id)])
            .map(drop)
    }
    pub fn end(&self, token: &str, session_id: &str) -> Result<()> {
        self.request("end", &[("token", token), ("session", session_id)])
            .map(drop)
    }
    pub fn offline(&self, token: &str) -> Result<()> {
        self.request("offline", &[("token", token)]).map(drop)
    }
    pub fn logout(&self, token: &str) -> Result<()> {
        self.request("logout", &[("token", token)]).map(drop)
    }
}

// The panel uses WinHTTP. Unix tools use system curl and pass credentials on stdin.
#[cfg(not(windows))]
fn curl_post(endpoint: &str, action: &str, body: &[u8]) -> Result<(u32, String)> {
    use std::{
        io::Write,
        process::{Command, Stdio},
    };
    let mut child = Command::new("curl")
        .args([
            "--disable",
            "--silent",
            "--proto",
            "=https",
            "--max-time",
            "5",
            "--max-filesize",
            "1048576",
            "--data-binary",
            "@-",
            "--write-out",
            "\n%{http_code}",
            &format!("{endpoint}/v1/{action}"),
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|_| DirectoryError::Unavailable)?;
    let write = child
        .stdin
        .take()
        .ok_or(DirectoryError::Unavailable)?
        .write_all(body);
    let out = child
        .wait_with_output()
        .map_err(|_| DirectoryError::Unavailable)?;
    if write.is_err() || !out.status.success() {
        return Err(DirectoryError::Unavailable);
    }
    let response = String::from_utf8(out.stdout).map_err(|_| DirectoryError::Unavailable)?;
    let (body, status) = response
        .rsplit_once('\n')
        .ok_or(DirectoryError::Unavailable)?;
    Ok((number(status)?, body.into()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_plain_and_described_rtc_responses() {
        let sdp = "v=0\r\na=ice-ufrag:ab+cd\r\n";
        let plain = RtcAnswer::decode(sdp.into()).unwrap();
        assert_eq!(plain.sdp, sdp);
        assert!(!plain.legacy_helper);
        for mode in ["legacy", "browser-first"] {
            let answer = RtcAnswer::decode(encode_row(&["rtc", mode, sdp])).unwrap();
            assert_eq!(answer.sdp, sdp);
            assert_eq!(answer.legacy_helper, mode == "legacy");
        }
        assert!(RtcAnswer::decode("rtc\tunanswered\t".into())
            .unwrap()
            .sdp
            .is_empty());
        assert!(RtcAnswer::decode("rtc\tbad\tsdp".into()).is_err());
    }

    #[test]
    fn snapshot_roundtrips_unicode_and_separators() {
        let s = Snapshot {
            updated_at: 12,
            devices: vec![Device {
                id: "a".into(),
                name: "客厅\t%+&".into(),
                status: DeviceStatus::Busy,
                last_seen: 10,
                room: 41,
            }],
            sessions: vec![Session {
                id: "s".into(),
                controller_id: "b".into(),
                target_id: "a".into(),
                phase: "pending".into(),
                path: String::new(),
            }],
        };
        assert_eq!(Snapshot::decode(&s.encode()).unwrap(), s);
        assert!(Snapshot::decode("snapshot\t1\ndevice\tid\t%FG\toffline\t0\t1").is_err());
    }

    #[test]
    fn legacy_web_devices_are_omitted_but_session_identity_is_preserved() {
        let web = "web-0123456789abcdef0123456789abcdef";
        let snapshot = Snapshot::decode(&format!(
            "snapshot\t12\ndevice\t{web}\tWeb\toffline\t10\t1\n\
             device\tweb-office-computer\tWeb\toffline\t10\t2\n\
             session\ts\t{web}\tweb-office-computer\tactive\tdirect_udp"
        ))
        .unwrap();
        assert_eq!(snapshot.devices.len(), 1);
        assert_eq!(snapshot.devices[0].id, "web-office-computer");
        assert_eq!(snapshot.sessions[0].controller_id, web);
        assert!(!is_web_controller(&format!("{web}0")));
        assert!(!is_web_controller(&web.replace('a', "z")));
    }

    #[test]
    fn requires_https_origin() {
        assert!(DirectoryClient::new(DEFAULT_ENDPOINT).is_ok());
        for invalid in [
            "http://localhost",
            "https://a@b",
            "https://example.com/p",
            "https://",
        ] {
            assert!(DirectoryClient::new(invalid).is_err());
        }
    }
}
