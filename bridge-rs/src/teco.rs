use std::io::Read;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpStream, UdpSocket};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

pub const TECO_UDP_HOST_PORT: u16 = 61515;
pub const TECO_TCP_HOST_PORT: u16 = 61516;
pub const TECO_PACKET_TAG: u16 = 0xABCD;
const TECO_REDUNDANT_SENDS: usize = 3;

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub struct PadState {
    pub up: bool,
    pub down: bool,
    pub left: bool,
    pub right: bool,
    pub a: bool,
    pub b: bool,
    pub start: bool,
}

impl PadState {
    pub fn to_key_mask(self) -> u32 {
        let mut key = 0u32;
        if self.up { key |= 1 << 0; }
        if self.down { key |= 1 << 1; }
        if self.left { key |= 1 << 2; }
        if self.right { key |= 1 << 3; }
        if self.start { key |= 1 << 4; }
        if self.a { key |= 1 << 6; }
        if self.b { key |= 1 << 7; }
        key
    }

    pub fn to_json(self) -> String {
        format!(
            "{{\"up\":{},\"down\":{},\"left\":{},\"right\":{},\"a\":{},\"b\":{},\"start\":{}}}",
            self.up, self.down, self.left, self.right, self.a, self.b, self.start
        )
    }
}

pub fn encode_ping_packet() -> [u8; 16] {
    let mut buf = [0u8; 16];
    buf[0..4].copy_from_slice(&16u32.to_le_bytes());
    buf[6..8].copy_from_slice(&TECO_PACKET_TAG.to_le_bytes());
    buf
}

pub fn encode_input_packet(seq: u16, key_mask: u32) -> [u8; 20] {
    let mut buf = [0u8; 20];
    buf[0..4].copy_from_slice(&20u32.to_le_bytes());
    buf[6..8].copy_from_slice(&TECO_PACKET_TAG.to_le_bytes());
    buf[8..10].copy_from_slice(&1u16.to_le_bytes()); // VC_PACKET_MAIN
    buf[10] = 0;                                     // VC_PACKET_SUB_INPUT1
    buf[12..14].copy_from_slice(&seq.to_le_bytes());
    buf[16..20].copy_from_slice(&key_mask.to_le_bytes());
    buf
}

#[derive(Clone)]
pub struct TecoSlotStatus {
    #[allow(dead_code)]
    pub slot: usize,
    pub phase: &'static str,
    pub connected: bool,
    pub host_address: String,
}

struct SharedClientState {
    phase: &'static str,
    host_ip: String,
    udp_host_port: u16,
    seq_time: u16,
    current_key: u32,
    udp_sender: Option<UdpSocket>,
    host_udp_addr: Option<SocketAddr>,
    tcp_stream: Option<TcpStream>,
}

/// Pure-Rust native TecoGamePad client mirroring InputClient.cs byte-for-byte.
pub struct TecoNativeClient {
    slot: usize,
    stop_flag: Arc<AtomicBool>,
    ready_flag: Arc<AtomicBool>,
    shared: Arc<Mutex<SharedClientState>>,
}

impl TecoNativeClient {
    #[allow(clippy::too_many_arguments)]
    pub fn spawn<F>(
        slot: usize,
        udp_host_port: u16,
        tcp_host_port: u16,
        explicit_host: Option<String>,
        primary_lan_ip: Option<Ipv4Addr>,
        prev_ready: Option<Arc<AtomicBool>>,
        on_status: F,
    ) -> Self
    where
        F: Fn(TecoSlotStatus) + Send + Sync + 'static,
    {
        let stop_flag = Arc::new(AtomicBool::new(false));
        let ready_flag = Arc::new(AtomicBool::new(false));
        let shared = Arc::new(Mutex::new(SharedClientState {
            phase: "DISCOVERING",
            host_ip: String::new(),
            udp_host_port,
            seq_time: 0,
            current_key: 0,
            udp_sender: None,
            host_udp_addr: None,
            tcp_stream: None,
        }));

        let stop_bg = Arc::clone(&stop_flag);
        let ready_bg = Arc::clone(&ready_flag);
        let shared_bg = Arc::clone(&shared);
        let cb = Arc::new(on_status);

        thread::spawn(move || {
            run_loop(
                slot,
                udp_host_port,
                tcp_host_port,
                explicit_host,
                primary_lan_ip,
                prev_ready,
                ready_bg,
                stop_bg,
                shared_bg,
                cb,
            );
        });

        Self {
            slot,
            stop_flag,
            ready_flag,
            shared,
        }
    }

    pub fn ready_flag(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.ready_flag)
    }

    pub fn update_state(&self, state: PadState) {
        let next_key = state.to_key_mask();
        let mut guard = match self.shared.lock() {
            Ok(g) => g,
            Err(_) => return,
        };
        if next_key == guard.current_key {
            return;
        }
        guard.current_key = next_key;
        if guard.phase != "READY" {
            return;
        }
        guard.seq_time = guard.seq_time.wrapping_add(1);
        let pkt = encode_input_packet(guard.seq_time, next_key);
        let base_port = guard.udp_host_port;
        if let (Some(sock), Some(dst)) = (&guard.udp_sender, guard.host_udp_addr) {
            let fb = if dst.port() != base_port {
                Some(SocketAddr::new(dst.ip(), base_port))
            } else {
                None
            };
            let mut last_err: Option<String> = None;
            let mut sent_ok = 0usize;
            for _ in 0..TECO_REDUNDANT_SENDS {
                match sock.send_to(&pkt, dst) {
                    Ok(_) => sent_ok += 1,
                    Err(e) => last_err = Some(e.to_string()),
                }
                if let Some(alt) = fb {
                    if let Err(e) = sock.send_to(&pkt, alt) {
                        last_err = Some(e.to_string());
                    }
                }
            }
            if let Some(err) = last_err {
                eprintln!("[P{}] UDP send error to {dst}: {err}", self.slot);
            } else if next_key != 0 {
                println!(
                    "[P{}] TX UDP key=0x{:02X} seq={} ({}x) -> {}",
                    self.slot, next_key, guard.seq_time, sent_ok, dst
                );
            }
        }
    }

    pub fn status(&self) -> TecoSlotStatus {
        let guard = self.shared.lock().unwrap();
        TecoSlotStatus {
            slot: self.slot,
            phase: guard.phase,
            connected: guard.phase == "READY",
            host_address: guard.host_ip.clone(),
        }
    }

    pub fn stop(&self) {
        self.stop_flag.store(true, Ordering::SeqCst);
        self.ready_flag.store(false, Ordering::SeqCst);
        if let Ok(mut guard) = self.shared.lock() {
            if let Some(tcp) = guard.tcp_stream.take() {
                let _ = tcp.shutdown(std::net::Shutdown::Both);
            }
            guard.udp_sender = None;
            guard.host_udp_addr = None;
            guard.phase = "CLOSED";
        }
    }
}

fn emit_status<F: Fn(TecoSlotStatus)>(
    slot: usize,
    shared: &Arc<Mutex<SharedClientState>>,
    cb: &F,
) {
    let st = {
        let g = shared.lock().unwrap();
        TecoSlotStatus {
            slot,
            phase: g.phase,
            connected: g.phase == "READY",
            host_address: g.host_ip.clone(),
        }
    };
    cb(st);
}

#[allow(clippy::too_many_arguments)]
fn run_loop<F: Fn(TecoSlotStatus) + Send + Sync + 'static>(
    slot: usize,
    udp_host_port: u16,
    tcp_host_port: u16,
    explicit_host: Option<String>,
    primary_lan_ip: Option<Ipv4Addr>,
    prev_ready: Option<Arc<AtomicBool>>,
    ready_flag: Arc<AtomicBool>,
    stop: Arc<AtomicBool>,
    shared: Arc<Mutex<SharedClientState>>,
    cb: Arc<F>,
) {
    while !stop.load(Ordering::SeqCst) {
        ready_flag.store(false, Ordering::SeqCst);
        {
            let mut g = shared.lock().unwrap();
            g.phase = "DISCOVERING";
            g.host_ip.clear();
            g.udp_sender = None;
            g.host_udp_addr = None;
            if let Some(tcp) = g.tcp_stream.take() {
                let _ = tcp.shutdown(std::net::Shutdown::Both);
            }
        }
        emit_status(slot, &shared, cb.as_ref());

        // Enforce strict P1 -> P2 -> P3 -> ... -> P8 TCP connection order in PICO PARK
        if let Some(ref prev) = prev_ready {
            while !stop.load(Ordering::SeqCst) && !prev.load(Ordering::SeqCst) {
                thread::sleep(Duration::from_millis(25));
            }
            if stop.load(Ordering::SeqCst) {
                return;
            }
            sleep_interruptible(&stop, Duration::from_millis(60));
            if stop.load(Ordering::SeqCst) {
                return;
            }
        }

        let (discovered, reply_bytes, _discovery_sock) =
            match discover_host(udp_host_port, &explicit_host, primary_lan_ip, &stop) {
                Some(v) => v,
                None => return,
            };

        let reply_hex: String = reply_bytes
            .iter()
            .take(32)
            .map(|b| format!("{b:02x}"))
            .collect();
        println!(
            "[P{slot}] Discovery reply from {discovered} ({}B: {reply_hex})",
            reply_bytes.len()
        );

        let host_ip = discovered.ip();
        let host_udp_port = if discovered.port() == 0 {
            udp_host_port
        } else {
            discovered.port()
        };

        {
            let mut g = shared.lock().unwrap();
            g.phase = "CONNECTING_TCP";
            g.host_ip = host_ip.to_string();
        }
        emit_status(slot, &shared, cb.as_ref());

        let (tcp_stream, _alias_ip) = match connect_tcp_with_alias(host_ip, tcp_host_port, slot) {
            Ok(pair) => pair,
            Err(e) => {
                eprintln!("[P{slot}] TCP connect to {host_ip}:{tcp_host_port} failed: {e}");
                sleep_interruptible(&stop, Duration::from_millis(1200));
                continue;
            }
        };

        // Match exact local IP used by TCP session AND prefer original TecoGamePad UDP source port 12343
        let tcp_local_ip = tcp_stream
            .local_addr()
            .map(|a| a.ip())
            .unwrap_or(IpAddr::V4(Ipv4Addr::UNSPECIFIED));

        let udp_sender = match UdpSocket::bind(SocketAddr::new(tcp_local_ip, 12343))
            .or_else(|_| UdpSocket::bind(SocketAddr::new(tcp_local_ip, 0)))
            .or_else(|_| UdpSocket::bind("0.0.0.0:0"))
        {
            Ok(s) => s,
            Err(_) => {
                sleep_interruptible(&stop, Duration::from_millis(1200));
                continue;
            }
        };

        let host_udp_addr = SocketAddr::new(host_ip, host_udp_port);
        let fallback_udp_addr = if host_udp_port != udp_host_port {
            Some(SocketAddr::new(host_ip, udp_host_port))
        } else {
            None
        };
        let udp_local_str = udp_sender
            .local_addr()
            .map(|a| a.to_string())
            .unwrap_or_else(|_| "?".into());
        let tcp_local_str = tcp_stream
            .local_addr()
            .map(|a| a.to_string())
            .unwrap_or_else(|_| "?".into());
        println!(
            "[P{slot}] Connected to PICO PARK at {host_ip} (UDP:{host_udp_port}, TCP:{tcp_host_port}) | local TCP={tcp_local_str} UDP={udp_local_str}"
        );

        let tcp_reader = match tcp_stream.try_clone() {
            Ok(r) => r,
            Err(_) => {
                sleep_interruptible(&stop, Duration::from_millis(1200));
                continue;
            }
        };

        let initial_pkt = {
            let mut g = shared.lock().unwrap();
            if stop.load(Ordering::SeqCst) {
                return;
            }
            g.tcp_stream = Some(tcp_stream);
            g.udp_sender = Some(udp_sender);
            g.host_udp_addr = Some(host_udp_addr);
            g.phase = "READY";
            encode_input_packet(g.seq_time, g.current_key)
        };
        ready_flag.store(true, Ordering::SeqCst);
        emit_status(slot, &shared, cb.as_ref());

        // Send initial state
        if let Ok(g) = shared.lock() {
            if let (Some(sock), Some(dst)) = (&g.udp_sender, g.host_udp_addr) {
                for _ in 0..TECO_REDUNDANT_SENDS {
                    let _ = sock.send_to(&initial_pkt, dst);
                    if let Some(fb) = fallback_udp_addr {
                        let _ = sock.send_to(&initial_pkt, fb);
                    }
                }
            }
        }

        // Monitor TCP connection liveness + send 1.0s FORCE_SEND_SEC keepalive
        let _ = tcp_reader.set_read_timeout(Some(Duration::from_millis(200)));
        let mut reader = tcp_reader;
        let mut buf = [0u8; 64];
        let mut last_keepalive = Instant::now();

        while !stop.load(Ordering::SeqCst) {
            match reader.read(&mut buf) {
                Ok(0) => break, // PICO PARK closed TCP session
                Ok(n) => {
                    let rx_hex: String = buf[..n].iter().map(|b| format!("{b:02x}")).collect();
                    println!("[P{slot}] TCP RX ({n}B: {rx_hex})");
                }
                Err(ref e)
                    if e.kind() == std::io::ErrorKind::WouldBlock
                        || e.kind() == std::io::ErrorKind::TimedOut => {}
                Err(_) => break,
            }

            if last_keepalive.elapsed() >= Duration::from_secs(1) {
                last_keepalive = Instant::now();
                if let Ok(g) = shared.lock() {
                    if let (Some(sock), Some(dst)) = (&g.udp_sender, g.host_udp_addr) {
                        let pkt = encode_input_packet(g.seq_time, g.current_key);
                        for _ in 0..TECO_REDUNDANT_SENDS {
                            let _ = sock.send_to(&pkt, dst);
                            if let Some(fb) = fallback_udp_addr {
                                let _ = sock.send_to(&pkt, fb);
                            }
                        }
                    }
                }
            }
        }

        if !stop.load(Ordering::SeqCst) {
            sleep_interruptible(&stop, Duration::from_millis(1000));
        }
    }
}

fn sleep_interruptible(stop: &AtomicBool, dur: Duration) {
    let start = Instant::now();
    while start.elapsed() < dur && !stop.load(Ordering::SeqCst) {
        thread::sleep(Duration::from_millis(50));
    }
}

fn discover_host(
    udp_host_port: u16,
    explicit_host: &Option<String>,
    primary_lan_ip: Option<Ipv4Addr>,
    stop: &AtomicBool,
) -> Option<(SocketAddr, Vec<u8>, UdpSocket)> {
    // Prefer original TecoGamePad discovery port 12342, fallback to ephemeral port
    let sock = UdpSocket::bind("0.0.0.0:12342")
        .or_else(|_| UdpSocket::bind("0.0.0.0:0"))
        .ok()?;
    let _ = sock.set_broadcast(true);
    let _ = sock.set_read_timeout(Some(Duration::from_millis(250)));

    let ping = encode_ping_packet();
    let mut targets: Vec<SocketAddr> = Vec::new();
    if let Some(h) = explicit_host {
        if let Ok(ip) = h.parse::<IpAddr>() {
            targets.push(SocketAddr::new(ip, udp_host_port));
        }
    } else {
        targets.push(SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), udp_host_port));
        targets.push(SocketAddr::new(IpAddr::V4(Ipv4Addr::BROADCAST), udp_host_port));
        if let Some(lan) = primary_lan_ip {
            targets.push(SocketAddr::new(IpAddr::V4(lan), udp_host_port));
            let oct = lan.octets();
            targets.push(SocketAddr::new(
                IpAddr::V4(Ipv4Addr::new(oct[0], oct[1], oct[2], 255)),
                udp_host_port,
            ));
        }
    }

    let mut recv_buf = [0u8; 256];
    let mut last_ping = Instant::now() - Duration::from_secs(10);

    while !stop.load(Ordering::SeqCst) {
        if last_ping.elapsed() >= Duration::from_millis(500) {
            last_ping = Instant::now();
            for &dst in &targets {
                let _ = sock.send_to(&ping, dst);
            }
        }
        match sock.recv_from(&mut recv_buf) {
            Ok((n, addr)) => return Some((addr, recv_buf[..n].to_vec(), sock)),
            Err(ref e)
                if e.kind() == std::io::ErrorKind::WouldBlock
                    || e.kind() == std::io::ErrorKind::TimedOut => {}
            Err(_) => {
                thread::sleep(Duration::from_millis(200));
            }
        }
    }
    None
}

fn connect_tcp_with_alias(
    host_ip: IpAddr,
    tcp_port: u16,
    slot: usize,
) -> std::io::Result<(TcpStream, Option<Ipv4Addr>)> {
    let target = SocketAddr::new(host_ip, tcp_port);

    // Note: std::net::TcpStream::connect does not expose local_addr bind without socket2/libc;
    // on Linux/Windows we can bind a specific local IP using pure Rust OS socket syscalls cleanly
    // OR let slot 1 use 127.0.0.1 and slots 2..8 bind 127.0.0.N!
    if host_ip == IpAddr::V4(Ipv4Addr::LOCALHOST) && (1..=8).contains(&slot) {
        let alias = Ipv4Addr::new(127, 0, 0, slot as u8);
        if let Ok(stream) = connect_tcp_bound(alias, target) {
            let _ = stream.set_nodelay(true);
            return Ok((stream, Some(alias)));
        }
    }

    let stream = TcpStream::connect_timeout(&target, Duration::from_secs(4))?;
    let _ = stream.set_nodelay(true);
    Ok((stream, None))
}

#[cfg(unix)]
fn connect_tcp_bound(local_ip: Ipv4Addr, target: SocketAddr) -> std::io::Result<TcpStream> {
    use std::os::unix::io::FromRawFd;

    #[repr(C)]
    struct SockAddrIn {
        sin_family: u16,
        sin_port: u16,
        sin_addr: u32,
        sin_zero: [u8; 8],
    }

    extern "C" {
        fn socket(domain: i32, ty: i32, protocol: i32) -> i32;
        fn bind(sockfd: i32, addr: *const SockAddrIn, addrlen: u32) -> i32;
        fn connect(sockfd: i32, addr: *const SockAddrIn, addrlen: u32) -> i32;
        fn close(fd: i32) -> i32;
    }

    const AF_INET: i32 = 2;
    const SOCK_STREAM: i32 = 1;

    let target_v4 = match target {
        SocketAddr::V4(v4) => v4,
        SocketAddr::V6(_) => return Err(std::io::Error::other("ipv6 unsupported")),
    };

    unsafe {
        let fd = socket(AF_INET, SOCK_STREAM, 0);
        if fd < 0 {
            return Err(std::io::Error::last_os_error());
        }

        let local = SockAddrIn {
            sin_family: AF_INET as u16,
            sin_port: 0,
            sin_addr: u32::from_ne_bytes(local_ip.octets()),
            sin_zero: [0; 8],
        };
        if bind(fd, &local, std::mem::size_of::<SockAddrIn>() as u32) != 0 {
            let err = std::io::Error::last_os_error();
            close(fd);
            return Err(err);
        }

        let remote = SockAddrIn {
            sin_family: AF_INET as u16,
            sin_port: target_v4.port().to_be(),
            sin_addr: u32::from_ne_bytes(target_v4.ip().octets()),
            sin_zero: [0; 8],
        };
        if connect(fd, &remote, std::mem::size_of::<SockAddrIn>() as u32) != 0 {
            let err = std::io::Error::last_os_error();
            close(fd);
            return Err(err);
        }

        Ok(TcpStream::from_raw_fd(fd))
    }
}

#[cfg(windows)]
fn connect_tcp_bound(local_ip: Ipv4Addr, target: SocketAddr) -> std::io::Result<TcpStream> {
    use std::os::windows::io::FromRawSocket;

    #[repr(C)]
    struct SockAddrIn {
        sin_family: u16,
        sin_port: u16,
        sin_addr: u32,
        sin_zero: [u8; 8],
    }

    #[link(name = "ws2_32")]
    extern "system" {
        fn socket(af: i32, ty: i32, protocol: i32) -> usize;
        fn bind(s: usize, name: *const SockAddrIn, namelen: i32) -> i32;
        fn connect(s: usize, name: *const SockAddrIn, namelen: i32) -> i32;
        fn closesocket(s: usize) -> i32;
        fn WSAGetLastError() -> i32;
    }

    const AF_INET: i32 = 2;
    const SOCK_STREAM: i32 = 1;
    const INVALID_SOCKET: usize = !0;

    // Ensure Winsock is initialized by std before raw Winsock call
    let _ = UdpSocket::bind("127.0.0.1:0");

    let target_v4 = match target {
        SocketAddr::V4(v4) => v4,
        SocketAddr::V6(_) => return Err(std::io::Error::other("ipv6 unsupported")),
    };

    unsafe {
        let sock = socket(AF_INET, SOCK_STREAM, 0);
        if sock == INVALID_SOCKET {
            return Err(std::io::Error::from_raw_os_error(WSAGetLastError()));
        }

        let local = SockAddrIn {
            sin_family: AF_INET as u16,
            sin_port: 0,
            sin_addr: u32::from_ne_bytes(local_ip.octets()),
            sin_zero: [0; 8],
        };
        if bind(sock, &local, std::mem::size_of::<SockAddrIn>() as i32) != 0 {
            let err = std::io::Error::from_raw_os_error(WSAGetLastError());
            closesocket(sock);
            return Err(err);
        }

        let remote = SockAddrIn {
            sin_family: AF_INET as u16,
            sin_port: target_v4.port().to_be(),
            sin_addr: u32::from_ne_bytes(target_v4.ip().octets()),
            sin_zero: [0; 8],
        };
        if connect(sock, &remote, std::mem::size_of::<SockAddrIn>() as i32) != 0 {
            let err = std::io::Error::from_raw_os_error(WSAGetLastError());
            closesocket(sock);
            return Err(err);
        }

        Ok(TcpStream::from_raw_socket(sock as u64))
    }
}
