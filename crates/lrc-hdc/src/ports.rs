//! 本地端口分配（规范 §3.3）：36000–36999 随机分配，冲突重试，最多 10 次。
//!
//! 端口用于 `hdc fport tcp:<local> <remote>`；只绑定 127.0.0.1（规范 §6）。

use std::collections::HashSet;
use std::net::TcpListener;

use crate::error::{ErrorCode, HdcError, HdcResult};
use crate::PORT_RANGE;

/// 最多尝试次数（规范 §3.3）。
pub const MAX_ATTEMPTS: usize = 10;

/// 可注入的端口占用探测（单测不真的 bind）。
pub trait PortProbe {
    /// true = 端口空闲可用。
    fn is_free(&self, port: u16) -> bool;
}

/// 真实探测：在 127.0.0.1 上试 bind。
pub struct RealProbe;

impl PortProbe for RealProbe {
    fn is_free(&self, port: u16) -> bool {
        TcpListener::bind(("127.0.0.1", port)).is_ok()
    }
}

/// 分配器：记录本会话已占用端口，避免同一进程重复分配。
pub struct PortAllocator<P: PortProbe = RealProbe> {
    probe: P,
    used: HashSet<u16>,
    rng: u64,
}

impl PortAllocator<RealProbe> {
    pub fn new() -> Self {
        let seed = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos() as u64)
            .unwrap_or(0x9E37_79B9_7F4A_7C15)
            ^ (std::process::id() as u64).wrapping_mul(0x2545_F491_4F6C_DD1D);
        Self::with_probe(RealProbe, seed)
    }
}

impl<P: PortProbe> PortAllocator<P> {
    pub fn with_probe(probe: P, seed: u64) -> Self {
        Self {
            probe,
            used: HashSet::new(),
            rng: if seed == 0 { 0x9E37_79B9_7F4A_7C15 } else { seed },
        }
    }

    fn next_u64(&mut self) -> u64 {
        // xorshift64*：无 rand 依赖，够随机
        let mut x = self.rng;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.rng = x;
        x.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    fn random_port(&mut self) -> u16 {
        let lo = *PORT_RANGE.start() as u64;
        let span = (*PORT_RANGE.end() as u64 - lo + 1) as u64;
        (lo + self.next_u64() % span) as u16
    }

    /// 分配一个空闲端口；最多尝试 [`MAX_ATTEMPTS`] 次。
    pub fn allocate(&mut self) -> HdcResult<u16> {
        for _ in 0..MAX_ATTEMPTS {
            let port = self.random_port();
            if self.used.contains(&port) {
                continue;
            }
            if self.probe.is_free(port) {
                self.used.insert(port);
                return Ok(port);
            }
        }
        Err(HdcError::new(
            ErrorCode::Fport,
            format!(
                "本地端口 {}-{} 连续 {} 次分配失败",
                PORT_RANGE.start(),
                PORT_RANGE.end(),
                MAX_ATTEMPTS
            ),
        ))
    }

    /// 会话结束时释放（只影响本进程的记录）。
    pub fn release(&mut self, port: u16) {
        self.used.remove(&port);
    }

    pub fn used_ports(&self) -> Vec<u16> {
        let mut v: Vec<u16> = self.used.iter().copied().collect();
        v.sort_unstable();
        v
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct AlwaysFree;
    impl PortProbe for AlwaysFree {
        fn is_free(&self, _: u16) -> bool {
            true
        }
    }

    #[test]
    fn allocates_inside_range_and_unique() {
        let mut a = PortAllocator::with_probe(AlwaysFree, 0x1234_5678);
        let mut seen = HashSet::new();
        for _ in 0..200 {
            let p = a.allocate().expect("应能分配");
            assert!(PORT_RANGE.contains(&p), "端口 {p} 越界");
            assert!(seen.insert(p), "端口 {p} 重复");
        }
        assert_eq!(a.used_ports().len(), 200);
    }

    #[test]
    fn skips_ports_that_are_busy() {
        struct BusyRange;
        impl PortProbe for BusyRange {
            fn is_free(&self, port: u16) -> bool {
                port > 36_010
            }
        }
        let mut a = PortAllocator::with_probe(BusyRange, 7);
        for _ in 0..50 {
            let port = a.allocate().unwrap();
            assert!(port > 36_010, "拿到被占用端口 {port}");
        }
    }

    #[test]
    fn gives_up_after_max_attempts() {
        struct AllBusy;
        impl PortProbe for AllBusy {
            fn is_free(&self, _: u16) -> bool {
                false
            }
        }
        let mut a = PortAllocator::with_probe(AllBusy, 3);
        let err = a.allocate().expect_err("全占用时必须报 E_FPORT");
        assert_eq!(err.code, ErrorCode::Fport);
    }

    #[test]
    fn release_frees_port_for_reuse() {
        let mut a = PortAllocator::with_probe(AlwaysFree, 42);
        let p = a.allocate().unwrap();
        assert!(a.used_ports().contains(&p));
        a.release(p);
        assert!(!a.used_ports().contains(&p));
    }
}