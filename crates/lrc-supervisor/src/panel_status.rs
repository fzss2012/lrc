//! Shared status text for the native personal-device panels.
use crate::personal::PersonalSnapshot;

pub struct PanelStatus {
    pub local: String,
    pub end_incoming: bool,
    pub paths: String,
    pub services: String,
}

impl PanelStatus {
    pub fn new(snapshot: &PersonalSnapshot, outgoing_path: Option<&str>) -> Self {
        let (mut incoming, mut recovering) = (false, None);
        for session in &snapshot.sessions {
            if session.target_id == snapshot.device_id {
                incoming = true;
                if session.phase == "recovering" {
                    recovering = Some(session);
                }
            }
        }
        let local = if !snapshot.allow {
            "被控已关闭".into()
        } else if let Some(name) = &snapshot.incoming_name {
            format!("正在被 {name} 控制")
        } else if let Some(session) = recovering {
            let name = snapshot
                .controller_name(&session.controller_id)
                .unwrap_or_else(|| "对方".into());
            format!("等待 {name} 重新连接")
        } else if snapshot.host_ready {
            "等待连接".into()
        } else {
            "正在准备".into()
        };
        let video = if !snapshot.allow {
            "已关闭"
        } else if snapshot.host_ready {
            "就绪"
        } else {
            "正在准备"
        };
        let ssh = if !snapshot.ssh_configured {
            "未配置"
        } else if !snapshot.ssh_enabled || !snapshot.allow {
            "已关闭"
        } else if snapshot.ssh_ready {
            "就绪"
        } else {
            "正在准备"
        };
        let incoming_path = snapshot.incoming_path.as_deref().map(|path| match path {
            // The host accepts both direct TCP and SSH forwards on the same listener.
            "tcp" => "TCP",
            path => path_name(path),
        });
        let paths = match (outgoing_path.map(path_name), incoming_path) {
            (Some(outgoing), Some(incoming)) => format!("主控 {outgoing} · 被控 {incoming}"),
            (Some(outgoing), None) => format!("主控 {outgoing}"),
            (None, Some(incoming)) => format!("被控 {incoming}"),
            (None, None) => "尚无活动会话".into(),
        };
        Self {
            local,
            end_incoming: incoming || snapshot.incoming_name.is_some(),
            paths: format!("传输路径　{paths}"),
            services: format!("本机画面服务　{video}　　SSH 隧道　{ssh}"),
        }
    }
}

pub fn path_name(path: &str) -> &str {
    match path {
        "direct_udp" => "UDP 直连",
        "webrtc" => "WebRTC 直连",
        "relay_udp" => "UDP 中继",
        "tcp" | "direct_tcp" => "TCP 直连",
        "tunnel" | "tunnel_tcp" | "ssh" | "ssh_tunnel" => "SSH 隧道",
        other => other,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lrc_directory::Session;

    #[test]
    fn outgoing_relay_is_visible_when_local_host_is_disabled() {
        let status = PanelStatus::new(&PersonalSnapshot::default(), Some("relay_udp"));
        assert_eq!(status.local, "被控已关闭");
        assert_eq!(status.paths, "传输路径　主控 UDP 中继");
        assert_eq!(status.services, "本机画面服务　已关闭　　SSH 隧道　未配置");
        assert!(!status.end_incoming);
    }

    #[test]
    fn recovering_incoming_session_can_be_ended_before_it_reports_a_path() {
        let mut snapshot = PersonalSnapshot {
            device_id: "local".into(),
            allow: true,
            sessions: vec![Session {
                id: "session".into(),
                controller_id: "peer".into(),
                target_id: "local".into(),
                phase: "recovering".into(),
                path: "direct_udp".into(),
            }],
            ..PersonalSnapshot::default()
        };
        let status = PanelStatus::new(&snapshot, None);
        assert_eq!(status.local, "等待 对方 重新连接");
        assert_eq!(status.paths, "传输路径　尚无活动会话");
        assert!(status.end_incoming);
        snapshot.sessions[0].controller_id = "web-0123456789abcdef0123456789abcdef".into();
        assert_eq!(
            PanelStatus::new(&snapshot, None).local,
            "等待 Web 浏览器 重新连接"
        );
    }
}
