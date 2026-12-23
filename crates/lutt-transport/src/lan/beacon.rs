//! 96-byte UDP:27778 LAN discovery beacon broadcaster and `SO_REUSEADDR` listener.

use crate::types::{DiscoveredLanHost, TransportError, TransportEvent};
use lutt_protocol::wire::{LanBeacon, LAN_BEACON_SIZE};
use socket2::{Domain, Protocol, Socket, Type};
use std::collections::HashMap;
use std::io::ErrorKind;
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4, UdpSocket};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// Default LAN beacon interval (2 seconds per specification).
pub const DEFAULT_BEACON_INTERVAL: Duration = Duration::from_secs(2);

/// Discovered LAN hosts expire if no beacon arrives for 10 seconds.
const BEACON_EXPIRY: Duration = Duration::from_secs(10);

/// Returns `true` for per-datagram/ICMP UDP receive errors that must be ignored
/// rather than aborting a non-blocking drain loop (e.g. Windows `WSAECONNRESET` 10054 / `WSAEMSGSIZE` 10040).
pub(crate) fn is_transient_udp_recv_error(e: &std::io::Error) -> bool {
    if matches!(e.kind(), ErrorKind::Interrupted | ErrorKind::ConnectionReset) {
        return true;
    }
    #[cfg(windows)]
    {
        if matches!(e.raw_os_error(), Some(10040 | 10051 | 10052 | 10054 | 10065)) {
            return true;
        }
    }
    false
}

#[cfg(windows)]
fn disable_udp_connreset(sock: &Socket) {
    use std::ffi::c_void;
    use std::os::windows::io::{AsRawSocket, RawSocket};
    // SIO_UDP_CONNRESET = IOC_IN (0x80000000) | IOC_VENDOR (0x18000000) | 12
    const SIO_UDP_CONNRESET: u32 = 0x9800_000C;
    #[link(name = "ws2_32")]
    extern "system" {
        fn WSAIoctl(
            s: RawSocket,
            dw_io_control_code: u32,
            lpv_in_buffer: *const c_void,
            cb_in_buffer: u32,
            lpv_out_buffer: *mut c_void,
            cb_out_buffer: u32,
            lpcb_bytes_returned: *mut u32,
            lp_overlapped: *mut c_void,
            lp_completion_routine: *const c_void,
        ) -> i32;
    }
    let enable: u32 = 0; // FALSE: suppress ICMP Port Unreachable -> WSAECONNRESET
    let mut bytes_returned: u32 = 0;
    unsafe {
        let _ = WSAIoctl(
            sock.as_raw_socket(),
            SIO_UDP_CONNRESET,
            (&enable as *const u32).cast::<c_void>(),
            std::mem::size_of::<u32>() as u32,
            std::ptr::null_mut(),
            0,
            &mut bytes_returned,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        );
    }
}

/// Creates a non-blocking UDPv4 socket with `SO_REUSEADDR` and `SO_BROADCAST` enabled.
pub fn bind_reusable_udp(bind_addr: SocketAddr) -> Result<UdpSocket, TransportError> {
    let domain = match bind_addr {
        SocketAddr::V4(_) => Domain::IPV4,
        SocketAddr::V6(_) => Domain::IPV6,
    };
    let sock = Socket::new(domain, Type::DGRAM, Some(Protocol::UDP))?;
    #[cfg(windows)]
    disable_udp_connreset(&sock);
    sock.set_reuse_address(true)?;
    if matches!(bind_addr, SocketAddr::V4(_)) {
        sock.set_broadcast(true)?;
    }
    // Enlarge OS UDP buffers (4 MiB) so 8-peer Mega-Town / 1.5 MB save bursts do not
    // overflow Windows' default 64 KiB socket buffer before user-space drains.
    let _ = sock.set_recv_buffer_size(4 * 1024 * 1024);
    let _ = sock.set_send_buffer_size(4 * 1024 * 1024);
    sock.bind(&bind_addr.into())?;
    sock.set_nonblocking(true)?;
    Ok(sock.into())
}

/// Broadcasts a 96-byte `LanBeacon` periodically over UDP.
pub struct LanBeaconBroadcaster {
    socket: UdpSocket,
    target: SocketAddr,
    interval: Duration,
    last_sent: Option<Instant>,
    beacon: LanBeacon,
}

impl LanBeaconBroadcaster {
    pub fn new(
        beacon: LanBeacon,
        beacon_port: u16,
        target_override: Option<SocketAddr>,
        interval: Duration,
    ) -> Result<Self, TransportError> {
        let bind = SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, 0));
        let socket = bind_reusable_udp(bind)?;
        let target = target_override
            .unwrap_or_else(|| SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::BROADCAST, beacon_port)));
        Ok(Self {
            socket,
            target,
            interval,
            last_sent: None,
            beacon,
        })
    }

    pub fn update_beacon(&mut self, beacon: LanBeacon) {
        self.beacon = beacon;
    }

    pub fn beacon_mut(&mut self) -> &mut LanBeacon {
        &mut self.beacon
    }

    /// Sends a beacon immediately if the interval has elapsed (or on first tick).
    pub fn tick(&mut self) {
        let due = match self.last_sent {
            None => true,
            Some(t) => t.elapsed() >= self.interval,
        };
        if due {
            let bytes = self.beacon.encode();
            let _ = self.socket.send_to(&bytes, self.target);
            self.last_sent = Some(Instant::now());
        }
    }

    /// Forces an immediate beacon send (used on host startup or state update).
    pub fn send_now(&mut self) {
        let bytes = self.beacon.encode();
        let _ = self.socket.send_to(&bytes, self.target);
        self.last_sent = Some(Instant::now());
    }
}

/// Listens on UDP:27778 (or custom port) with `SO_REUSEADDR` to discover LAN hosts.
pub struct LanDiscoverer {
    socket: UdpSocket,
    hosts: HashMap<SocketAddr, (DiscoveredLanHost, Instant)>,
}

impl LanDiscoverer {
    /// Binds to `0.0.0.0:<port>` with `SO_REUSEADDR` so multiple local clients can listen simultaneously.
    pub fn bind(port: u16) -> Result<Self, TransportError> {
        let addr = SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, port));
        Self::bind_addr(addr)
    }

    /// Binds to a specific local address (e.g. `127.0.0.1:<port>` for isolated loopback tests).
    pub fn bind_addr(addr: SocketAddr) -> Result<Self, TransportError> {
        let socket = bind_reusable_udp(addr)?;
        Ok(Self {
            socket,
            hosts: HashMap::new(),
        })
    }

    pub fn local_addr(&self) -> Result<SocketAddr, TransportError> {
        Ok(self.socket.local_addr()?)
    }

    /// Non-blocking poll draining incoming 96-byte LAN beacons and returning discovery events.
    pub fn poll(&mut self) -> Vec<TransportEvent> {
        let mut events = Vec::new();
        let mut buf = [0u8; 256];
        for _ in 0..512 {
            match self.socket.recv_from(&mut buf) {
                Ok((len, src)) => {
                    if len != LAN_BEACON_SIZE {
                        continue;
                    }
                    let Ok(beacon) = LanBeacon::decode(&buf[..len]) else {
                        continue;
                    };
                    if !beacon.is_compatible() {
                        continue;
                    }
                    let game_addr = SocketAddr::new(src.ip(), beacon.game_port);
                    let now = Instant::now();
                    let unix_ms = SystemTime::now()
                        .duration_since(UNIX_EPOCH)
                        .map(|d| d.as_millis() as u64)
                        .unwrap_or(0);
                    let changed = self
                        .hosts
                        .get(&game_addr)
                        .map(|(entry, _)| entry.beacon != beacon)
                        .unwrap_or(true);
                    self.hosts.insert(
                        game_addr,
                        (
                            DiscoveredLanHost {
                                addr: game_addr,
                                beacon: beacon.clone(),
                                last_seen_unix_ms: unix_ms,
                            },
                            now,
                        ),
                    );
                    if changed {
                        events.push(TransportEvent::LanHostDiscovered(beacon));
                    }
                }
                Err(e) if e.kind() == ErrorKind::WouldBlock => break,
                Err(e) if is_transient_udp_recv_error(&e) => continue,
                Err(_) => break,
            }
        }
        let now = Instant::now();
        self.hosts
            .retain(|_, (_, seen)| now.duration_since(*seen) < BEACON_EXPIRY);
        events
    }

    /// Returns all currently live discovered LAN hosts (with their connectable `SocketAddr`).
    pub fn hosts(&self) -> Vec<DiscoveredLanHost> {
        self.hosts.values().map(|(h, _)| h.clone()).collect()
    }
}
