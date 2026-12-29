//! Optional per-session IPv4 egress. Only the LRC endpoint socket is affected.
//! REGISTER/CONNECT, NAT probes, relay traffic and UdpConn all keep that socket.

use std::io;
use std::net::{SocketAddr, SocketAddrV4, UdpSocket};
use std::time::Duration;

use super::REGISTER_TIMEOUT;

const ENV: &str = "LRC_UDP_INTERFACE";

/// Leave time for the default route within a managed client's 3 s discovery budget.
const PINNED_TIMEOUT: Duration = Duration::from_secs(1);

/// Use only the explicitly configured interface. A caller adding an optional
/// ICE candidate must omit it if pinning fails, never silently change routes.
pub fn bind_pinned_v4(signal: SocketAddrV4) -> io::Result<UdpSocket> {
    let setting = std::env::var(ENV).unwrap_or_default();
    let setting = setting.trim();
    if setting.is_empty() || setting.eq_ignore_ascii_case("off") {
        return Err(io::ErrorKind::Unsupported.into());
    }
    let socket = UdpSocket::bind((std::net::Ipv4Addr::UNSPECIFIED, 0))?;
    platform::pin(&socket, resolve(signal, setting)?)?;
    Ok(socket)
}

pub(super) struct Signaling<'a> {
    socket: &'a UdpSocket,
    relay: SocketAddr,
    pinned: bool,
}

impl<'a> Signaling<'a> {
    pub(super) fn new(socket: &'a UdpSocket, relay: SocketAddr) -> Self {
        let setting = std::env::var(ENV).unwrap_or_default();
        Self::configure(socket, relay, setting.trim())
    }

    fn configure(socket: &'a UdpSocket, relay: SocketAddr, setting: &str) -> Self {
        let mut request = Self {
            socket,
            relay,
            pinned: false,
        };
        let SocketAddr::V4(signal) = relay else {
            return request;
        };
        if setting.is_empty() || setting.eq_ignore_ascii_case("off") {
            return request;
        }
        match resolve(signal, setting).and_then(|index| {
            platform::pin(socket, index)?;
            Ok(index)
        }) {
            Ok(index) => {
                request.pinned = true;
                log::info!("LRC UDP 信令和 P2P 共用网卡 index={index}");
            }
            Err(err) => log::warn!("{ENV} 无法固定 UDP 出口，沿用系统路由：{err}"),
        }
        request
    }

    /// A failed send or no reply on the first attempt releases the preference.
    /// Keep the source port and existing socket options when retrying.
    pub(super) fn send(&mut self, packet: &[u8], attempt: u32) -> io::Result<Duration> {
        if self.pinned {
            if attempt == 0 && self.socket.send_to(packet, self.relay).is_ok() {
                return Ok(PINNED_TIMEOUT);
            }
            log::warn!("固定出口未收到信令回复，改用系统路由重试");
            platform::pin(self.socket, 0)?;
            self.pinned = false;
        }
        self.socket.send_to(packet, self.relay)?;
        Ok(REGISTER_TIMEOUT)
    }
}

fn resolve(signal: SocketAddrV4, setting: &str) -> io::Result<u32> {
    if setting.eq_ignore_ascii_case("signal") {
        platform::signal_index(signal)
    } else if let Some(value) = setting.strip_prefix("index:") {
        value
            .parse::<u32>()
            .ok()
            .filter(|i| *i > 0)
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "网卡索引应为正整数"))
    } else {
        platform::named_index(setting)
    }
}

#[cfg(target_os = "linux")]
mod platform {
    use super::*;
    use std::ffi::CString;
    use std::net::Ipv4Addr;
    use std::os::fd::AsRawFd;
    use std::ptr;

    pub(super) fn named_index(name: &str) -> io::Result<u32> {
        let name = CString::new(name)?;
        // SAFETY: name is NUL-terminated and remains alive through the lookup.
        let index = unsafe { libc::if_nametoindex(name.as_ptr()) };
        if index == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(index)
    }

    pub(super) fn signal_index(signal: SocketAddrV4) -> io::Result<u32> {
        // Query the kernel's route without transmitting a packet or connecting
        // the session socket (which must still accept arbitrary peer addresses).
        let route = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0))?;
        route.connect(signal)?;
        let source = route.local_addr()?.ip();
        let mut head = ptr::null_mut();
        // SAFETY: getifaddrs writes the list head on success. Each AF_INET
        // entry then has a sockaddr_in and a C interface name. No borrowed
        // pointers escape the traversal, and freeifaddrs runs exactly once.
        let mut index = 0;
        unsafe {
            if libc::getifaddrs(&mut head) != 0 {
                return Err(io::Error::last_os_error());
            }
            let mut next = head;
            while let Some(entry) = next.as_ref() {
                next = entry.ifa_next;
                let Some(addr) = entry.ifa_addr.as_ref() else {
                    continue;
                };
                if addr.sa_family as i32 == libc::AF_INET && !entry.ifa_name.is_null() {
                    let ipv4 = &*entry.ifa_addr.cast::<libc::sockaddr_in>();
                    if Ipv4Addr::from(ipv4.sin_addr.s_addr.to_ne_bytes()) == source {
                        index = libc::if_nametoindex(entry.ifa_name);
                        break;
                    }
                }
            }
            libc::freeifaddrs(head);
        }
        if index == 0 {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                "未找到信令出口网卡",
            ));
        }
        Ok(index)
    }

    pub(super) fn pin(socket: &UdpSocket, index: u32) -> io::Result<()> {
        // IPv4 IP_UNICAST_IF takes a 32-bit index in network byte order.
        let value = index.to_be_bytes();
        // SAFETY: the socket descriptor and value bytes are live during this call.
        let result = unsafe {
            libc::setsockopt(
                socket.as_raw_fd(),
                libc::IPPROTO_IP,
                libc::IP_UNICAST_IF,
                value.as_ptr().cast(),
                value.len() as libc::socklen_t,
            )
        };
        if result != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }
}

#[cfg(windows)]
mod platform {
    use super::*;
    use std::os::windows::io::AsRawSocket;
    use windows::core::PCWSTR;
    use windows::Win32::NetworkManagement::{
        IpHelper::{ConvertInterfaceAliasToLuid, ConvertInterfaceLuidToIndex, GetBestInterface},
        Ndis::NET_LUID_LH,
    };
    use windows::Win32::Networking::WinSock::{
        setsockopt, WSAGetLastError, IPPROTO_IP, IP_UNICAST_IF, SOCKET, SOCKET_ERROR,
    };

    fn check(code: u32) -> io::Result<()> {
        if code == 0 {
            Ok(())
        } else {
            Err(io::Error::from_raw_os_error(code as i32))
        }
    }

    pub(super) fn named_index(name: &str) -> io::Result<u32> {
        let name: Vec<_> = name.encode_utf16().chain([0]).collect();
        let mut luid = NET_LUID_LH::default();
        let mut index = 0;
        // SAFETY: the alias is NUL-terminated and both output buffers are live.
        unsafe {
            check(ConvertInterfaceAliasToLuid(PCWSTR(name.as_ptr()), &mut luid).0)?;
            check(ConvertInterfaceLuidToIndex(&luid, &mut index).0)?;
        }
        Ok(index)
    }

    pub(super) fn signal_index(signal: SocketAddrV4) -> io::Result<u32> {
        let mut index = 0;
        let addr = u32::from_ne_bytes(signal.ip().octets());
        // SAFETY: addr contains the IPv4 network bytes and index is writable.
        check(unsafe { GetBestInterface(addr, &mut index) })?;
        Ok(index)
    }

    pub(super) fn pin(socket: &UdpSocket, index: u32) -> io::Result<()> {
        let raw = SOCKET(socket.as_raw_socket() as usize);
        // SAFETY: both the socket and the network-order u32 bytes are live.
        unsafe {
            if setsockopt(raw, IPPROTO_IP.0, IP_UNICAST_IF, Some(&index.to_be_bytes()))
                == SOCKET_ERROR
            {
                return Err(io::Error::from_raw_os_error(WSAGetLastError().0));
            }
        }
        Ok(())
    }
}

#[cfg(not(any(target_os = "linux", windows)))]
mod platform {
    use super::*;

    pub(super) fn named_index(_: &str) -> io::Result<u32> {
        Err(io::ErrorKind::Unsupported.into())
    }
    pub(super) fn signal_index(_: SocketAddrV4) -> io::Result<u32> {
        Err(io::ErrorKind::Unsupported.into())
    }
    pub(super) fn pin(_: &UdpSocket, _: u32) -> io::Result<()> {
        Err(io::ErrorKind::Unsupported.into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn endpoint() -> UdpSocket {
        let socket = UdpSocket::bind("127.0.0.1:0").unwrap();
        socket
            .set_read_timeout(Some(Duration::from_secs(1)))
            .unwrap();
        socket
    }

    #[test]
    fn disabled_or_invalid_preference_keeps_normal_signaling() {
        let signal = endpoint();
        for setting in [
            "",
            "off",
            "index:0",
            "index:abc",
            "index:4294967296",
            "lrc-invalid-interface",
        ] {
            let socket = UdpSocket::bind("0.0.0.0:0").unwrap();
            let mut request = Signaling::configure(&socket, signal.local_addr().unwrap(), setting);
            assert!(!request.pinned);
            assert_eq!(request.send(b"request", 0).unwrap(), REGISTER_TIMEOUT);
            let mut buf = [0; 32];
            assert_eq!(signal.recv_from(&mut buf).unwrap().0, 7);
            assert_eq!(&buf[..7], b"request");
        }
    }

    #[cfg(target_os = "linux")]
    fn actual_index(socket: &UdpSocket) -> u32 {
        use std::os::fd::AsRawFd;
        let mut value = [0u8; 4];
        let mut len = value.len() as libc::socklen_t;
        // SAFETY: the kernel receives the output buffer's actual length.
        let result = unsafe {
            libc::getsockopt(
                socket.as_raw_fd(),
                libc::IPPROTO_IP,
                libc::IP_UNICAST_IF,
                value.as_mut_ptr().cast(),
                &mut len,
            )
        };
        assert_eq!(result, 0, "{}", io::Error::last_os_error());
        assert_eq!(len, 4);
        u32::from_be_bytes(value)
    }

    #[cfg(any(target_os = "linux", windows))]
    #[test]
    fn pinned_socket_keeps_source_port_for_peer_and_route_retry() {
        let signal = endpoint();
        let peer = endpoint();
        let socket = UdpSocket::bind("0.0.0.0:0").unwrap();
        let mut request = Signaling::configure(&socket, signal.local_addr().unwrap(), "signal");
        assert!(request.pinned);
        assert_eq!(request.send(b"request", 0).unwrap(), PINNED_TIMEOUT);
        let mut buf = [0; 32];
        let (len, source) = signal.recv_from(&mut buf).unwrap();
        assert_eq!(&buf[..len], b"request");
        socket.send_to(b"p2p", peer.local_addr().unwrap()).unwrap();
        assert_eq!(peer.recv_from(&mut buf).unwrap(), (3, source));
        #[cfg(target_os = "linux")]
        {
            let index = platform::named_index("lo").unwrap();
            assert_eq!(actual_index(&socket), index);
            assert_eq!(actual_index(&peer), 0);
        }
        assert_eq!(request.send(b"retry", 1).unwrap(), REGISTER_TIMEOUT);
        assert!(!request.pinned);
        assert_eq!(signal.recv_from(&mut buf).unwrap(), (5, source));
        #[cfg(target_os = "linux")]
        assert_eq!(actual_index(&socket), 0);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn explicit_adapter_name_and_index_match_signal_route() {
        let destination = "127.0.0.1:7801".parse().unwrap();
        let selected = resolve(destination, "signal").unwrap();
        assert_eq!(resolve(destination, "lo").unwrap(), selected);
        assert_eq!(
            resolve(destination, &format!("index:{selected}")).unwrap(),
            selected
        );
    }
}
