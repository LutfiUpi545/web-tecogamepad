mod json;
mod qr;
mod teco;
mod ws;

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
use std::net::{IpAddr, Ipv4Addr, TcpListener, TcpStream, UdpSocket};
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use json::{escape_json, get_bool, get_object, get_str, get_usize};
use teco::{PadState, TecoNativeClient, TECO_TCP_HOST_PORT, TECO_UDP_HOST_PORT};
use ws::{compute_accept_key, split_ws, WsSender};

const MAX_PLAYERS: usize = 8;

// Embedded web assets (zero external files needed at runtime!)
const ASSET_INDEX_HTML: &[u8] = include_bytes!("../../public/index.html");
const ASSET_STYLES_CSS: &[u8] = include_bytes!("../../public/styles.css");
const ASSET_CONTROLLER_JS: &[u8] = include_bytes!("../../public/controller.js");
const ASSET_HOST_HTML: &[u8] = include_bytes!("../../public/host.html");
const ASSET_HOST_CSS: &[u8] = include_bytes!("../../public/host.css");
const ASSET_HOST_JS: &[u8] = include_bytes!("../../public/host.js");
const ASSET_ICON_SVG: &[u8] = include_bytes!("../../public/icon.svg");
const ASSET_MANIFEST: &[u8] = include_bytes!("../../public/manifest.webmanifest");
const ASSET_SW_JS: &[u8] = include_bytes!("../../public/sw.js");

struct PlayerRecord {
    slot: usize,
    id: String,
    input_source: String,
    device_label: String,
    muted: bool,
    pico_connected: bool,
    pico_phase: &'static str,
    state: PadState,
    connected_at: u128,
    ws: WsSender,
    ws_id: u64,
    teco: TecoNativeClient,
}

struct AppState {
    port: u16,
    udp_port: u16,
    tcp_port: u16,
    pico_host: Option<String>,
    lan_ip: Ipv4Addr,
    next_ws_id: u64,
    players: HashMap<usize, PlayerRecord>,
    hosts: HashMap<u64, WsSender>,
}

impl AppState {
    fn build_meta_json(&self) -> String {
        let ip_str = self.lan_ip.to_string();
        let ctrl_url = format!("http://{ip_str}:{}/", self.port);
        let host_url = format!("http://127.0.0.1:{}/host", self.port);

        let mut ready_count = 0usize;
        let mut discovered_host = String::new();
        for p in self.players.values() {
            let st = p.teco.status();
            if st.connected {
                ready_count += 1;
            }
            if !st.host_address.is_empty() && discovered_host.is_empty() {
                discovered_host = st.host_address;
            }
        }

        let disc_json = if discovered_host.is_empty() {
            "null".to_string()
        } else {
            escape_json(&discovered_host)
        };

        format!(
            concat!(
                "{{\"port\":{},\"primaryIp\":{},",
                "\"addresses\":[{{\"name\":\"LAN\",\"address\":{}}}],",
                "\"controllerUrl\":{},\"hostUrl\":{},\"maxPlayers\":{},",
                "\"virtualBridgeConnected\":false,",
                "\"tecoNative\":{{\"enabled\":true,\"udpHostPort\":{},\"tcpHostPort\":{},\"discoveredHost\":{},\"readyCount\":{}}}}}"
            ),
            self.port,
            escape_json(&ip_str),
            escape_json(&ip_str),
            escape_json(&ctrl_url),
            escape_json(&host_url),
            MAX_PLAYERS,
            self.udp_port,
            self.tcp_port,
            disc_json,
            ready_count
        )
    }

    fn build_players_json(&self) -> String {
        let mut items = Vec::new();
        for slot in 1..=MAX_PLAYERS {
            if let Some(p) = self.players.get(&slot) {
                let st = p.teco.status();
                items.push(format!(
                    "{{\"slot\":{},\"id\":{},\"inputSource\":{},\"deviceLabel\":{},\"muted\":{},\"picoConnected\":{},\"picoPhase\":{},\"state\":{},\"connectedAt\":{}}}",
                    p.slot,
                    escape_json(&p.id),
                    escape_json(&p.input_source),
                    escape_json(&p.device_label),
                    p.muted,
                    st.connected,
                    escape_json(st.phase),
                    p.state.to_json(),
                    p.connected_at
                ));
            }
        }
        format!("[{}]", items.join(","))
    }

    fn broadcast_hosts(&self, msg: &str) {
        for h in self.hosts.values() {
            let _ = h.send_text(msg);
        }
    }

    fn find_free_slot(&self, preferred: Option<usize>) -> Option<usize> {
        if let Some(s) = preferred {
            if (1..=MAX_PLAYERS).contains(&s) && !self.players.contains_key(&s) {
                return Some(s);
            }
        }
        (1..=MAX_PLAYERS).find(|s| !self.players.contains_key(s))
    }

    fn find_slot_by_ws(&self, ws_id: u64) -> Option<usize> {
        self.players.values().find(|p| p.ws_id == ws_id).map(|p| p.slot)
    }
}

fn spawn_teco_for_slot(
    state: &Arc<Mutex<AppState>>,
    slot: usize,
    udp_port: u16,
    tcp_port: u16,
    pico_host: Option<String>,
    lan_ip: Option<Ipv4Addr>,
) -> TecoNativeClient {
    let state_cb = Arc::clone(state);
    TecoNativeClient::spawn(slot, udp_port, tcp_port, pico_host, lan_ip, move |slot_st| {
        let mut s = state_cb.lock().unwrap();
        let target_ws = if let Some(p) = s.players.get_mut(&slot) {
            p.pico_connected = slot_st.connected;
            p.pico_phase = slot_st.phase;
            Some(p.ws.clone())
        } else {
            None
        };
        if let Some(ws_sender) = target_ws {
            let msg = format!(
                "{{\"type\":\"pico_status\",\"connected\":{},\"phase\":{}}}",
                slot_st.connected,
                escape_json(slot_st.phase)
            );
            let _ = ws_sender.send_text(&msg);
            let meta_msg = format!("{{\"type\":\"meta\",\"meta\":{}}}", s.build_meta_json());
            let players_msg = format!("{{\"type\":\"players\",\"players\":{}}}", s.build_players_json());
            s.broadcast_hosts(&meta_msg);
            s.broadcast_hosts(&players_msg);
        }
    })
}

fn detect_primary_lan_ipv4() -> Ipv4Addr {
    // Standard cross-platform UDP route lookup (sends zero packets on the wire!)
    if let Ok(sock) = UdpSocket::bind("0.0.0.0:0") {
        if sock.connect("192.0.2.1:80").is_ok() || sock.connect("8.8.8.8:80").is_ok() {
            if let Ok(local) = sock.local_addr() {
                if let IpAddr::V4(v4) = local.ip() {
                    if !v4.is_loopback() && !v4.is_unspecified() {
                        return v4;
                    }
                }
            }
        }
    }
    Ipv4Addr::LOCALHOST
}

fn url_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let Ok(hex) = std::str::from_utf8(&bytes[i + 1..i + 3]) {
                if let Ok(v) = u8::from_str_radix(hex, 16) {
                    out.push(v);
                    i += 3;
                    continue;
                }
            }
        } else if bytes[i] == b'+' {
            out.push(b' ');
            i += 1;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn query_param(query: &str, key: &str) -> Option<String> {
    for pair in query.split('&') {
        if let Some((k, v)) = pair.split_once('=') {
            if k == key {
                return Some(url_decode(v));
            }
        }
    }
    None
}

fn write_http_response(
    stream: &mut TcpStream,
    status: &str,
    content_type: &str,
    cache_control: &str,
    body: &[u8],
) {
    let hdr = format!(
        "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nCache-Control: {cache_control}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    let _ = stream.write_all(hdr.as_bytes());
    let _ = stream.write_all(body);
    let _ = stream.flush();
}

fn handle_connection(stream: TcpStream, state: Arc<Mutex<AppState>>) {
    let _ = stream.set_nodelay(true);
    let mut reader = match stream.try_clone() {
        Ok(clone) => BufReader::new(clone),
        Err(_) => return,
    };

    let mut request_line = String::new();
    if reader.read_line(&mut request_line).unwrap_or(0) == 0 {
        return;
    }
    let parts: Vec<&str> = request_line.split_whitespace().collect();
    if parts.len() < 2 {
        return;
    }
    let raw_target = parts[1];
    let (path, query) = raw_target.split_once('?').unwrap_or((raw_target, ""));

    let mut headers: HashMap<String, String> = HashMap::new();
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line).unwrap_or(0) == 0 {
            break;
        }
        let trimmed = line.trim_end_matches(['\r', '\n']);
        if trimmed.is_empty() {
            break;
        }
        if let Some((k, v)) = trimmed.split_once(':') {
            headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_string());
        }
    }

    // Handle WebSocket upgrade on /ws
    if path == "/ws" {
        if let Some(ws_key) = headers.get("sec-websocket-key") {
            let accept = compute_accept_key(ws_key);
            let mut s = stream;
            let resp = format!(
                "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {accept}\r\n\r\n"
            );
            if s.write_all(resp.as_bytes()).is_err() || s.flush().is_err() {
                return;
            }
            let role = query_param(query, "role").unwrap_or_else(|| "player".to_string());
            handle_ws(s, role, state);
            return;
        }
    }

    let mut s = stream;
    match path {
        "/" | "/index.html" => write_http_response(&mut s, "200 OK", "text/html; charset=utf-8", "public, max-age=86400", ASSET_INDEX_HTML),
        "/styles.css" => write_http_response(&mut s, "200 OK", "text/css; charset=utf-8", "public, max-age=86400", ASSET_STYLES_CSS),
        "/controller.js" => write_http_response(&mut s, "200 OK", "application/javascript; charset=utf-8", "public, max-age=86400", ASSET_CONTROLLER_JS),
        "/host" | "/host/" | "/host.html" => write_http_response(&mut s, "200 OK", "text/html; charset=utf-8", "no-store", ASSET_HOST_HTML),
        "/host.css" => write_http_response(&mut s, "200 OK", "text/css; charset=utf-8", "public, max-age=86400", ASSET_HOST_CSS),
        "/host.js" => write_http_response(&mut s, "200 OK", "application/javascript; charset=utf-8", "public, max-age=86400", ASSET_HOST_JS),
        "/icon.svg" => write_http_response(&mut s, "200 OK", "image/svg+xml", "public, max-age=86400", ASSET_ICON_SVG),
        "/manifest.webmanifest" => write_http_response(&mut s, "200 OK", "application/manifest+json", "public, max-age=86400", ASSET_MANIFEST),
        "/sw.js" => write_http_response(&mut s, "200 OK", "application/javascript; charset=utf-8", "no-cache", ASSET_SW_JS),
        "/api/info" => {
            let body = {
                let st = state.lock().unwrap();
                format!("{{\"meta\":{},\"players\":{}}}", st.build_meta_json(), st.build_players_json())
            };
            write_http_response(&mut s, "200 OK", "application/json; charset=utf-8", "no-store", body.as_bytes());
        }
        "/api/qr.svg" => {
            let target = query_param(query, "url").unwrap_or_else(|| {
                let st = state.lock().unwrap();
                format!("http://{}:{}/", st.lan_ip, st.port)
            });
            match qr::generate_qr_svg(&target) {
                Ok(svg) => write_http_response(&mut s, "200 OK", "image/svg+xml", "no-store", svg.as_bytes()),
                Err(err) => write_http_response(&mut s, "400 Bad Request", "text/plain", "no-store", err.as_bytes()),
            }
        }
        _ => write_http_response(&mut s, "404 Not Found", "text/plain; charset=utf-8", "no-store", b"Not found"),
    }
}

fn handle_ws(stream: TcpStream, role: String, state: Arc<Mutex<AppState>>) {
    let (mut reader, sender) = match split_ws(stream) {
        Ok(pair) => pair,
        Err(_) => return,
    };

    let ws_id = {
        let mut st = state.lock().unwrap();
        st.next_ws_id += 1;
        st.next_ws_id
    };

    if role == "host" {
        let init_msg = {
            let mut st = state.lock().unwrap();
            st.hosts.insert(ws_id, sender.clone());
            format!(
                "{{\"type\":\"init\",\"meta\":{},\"players\":{}}}",
                st.build_meta_json(),
                st.build_players_json()
            )
        };
        let _ = sender.send_text(&init_msg);

        while let Ok(Some(text)) = reader.read_text() {
            match get_str(&text, "type").as_deref() {
                Some("kick") => {
                    if let Some(slot) = get_usize(&text, "slot") {
                        let target_ws = {
                            let st = state.lock().unwrap();
                            if let Some(p) = st.players.get(&slot) {
                                p.teco.update_state(PadState::default());
                                Some(p.ws.clone())
                            } else {
                                None
                            }
                        };
                        if let Some(tws) = target_ws {
                            let _ = tws.send_text("{\"type\":\"kicked\"}");
                            tws.close();
                        }
                    }
                }
                Some("mute") => {
                    if let Some(slot) = get_usize(&text, "slot") {
                        let muted = get_bool(&text, "muted");
                        let mut st = state.lock().unwrap();
                        if let Some(p) = st.players.get_mut(&slot) {
                            p.muted = muted;
                            p.teco.update_state(if muted { PadState::default() } else { p.state });
                            let players_msg =
                                format!("{{\"type\":\"players\",\"players\":{}}}", st.build_players_json());
                            st.broadcast_hosts(&players_msg);
                            println!("[Host] P{slot} {}", if muted { "muted" } else { "unmuted" });
                        }
                    }
                }
                Some("reassign") => {
                    let from = match get_usize(&text, "from") {
                        Some(v) if (1..=MAX_PLAYERS).contains(&v) => v,
                        _ => continue,
                    };
                    let to = match get_usize(&text, "to") {
                        Some(v) if (1..=MAX_PLAYERS).contains(&v) => v,
                        _ => continue,
                    };
                    if from == to {
                        continue;
                    }

                    let mut notifications: Vec<(WsSender, String)> = Vec::new();
                    {
                        let mut st = state.lock().unwrap();
                        if !st.players.contains_key(&from) {
                            continue;
                        }

                        if st.players.contains_key(&to) {
                            // Live swap: keep both active PICO PARK TCP/UDP sessions alive and swap phone routing!
                            let mut pa = st.players.remove(&from).unwrap();
                            let mut pb = st.players.remove(&to).unwrap();

                            std::mem::swap(&mut pa.teco, &mut pb.teco);
                            pa.slot = to;
                            pb.slot = from;

                            let st_a = pa.teco.status();
                            pa.pico_connected = st_a.connected;
                            pa.pico_phase = st_a.phase;
                            pa.teco.update_state(if pa.muted { PadState::default() } else { pa.state });

                            let st_b = pb.teco.status();
                            pb.pico_connected = st_b.connected;
                            pb.pico_phase = st_b.phase;
                            pb.teco.update_state(if pb.muted { PadState::default() } else { pb.state });

                            notifications.push((
                                pa.ws.clone(),
                                format!("{{\"type\":\"assigned\",\"slot\":{},\"picoConnected\":{}}}", pa.slot, pa.pico_connected),
                            ));
                            notifications.push((
                                pb.ws.clone(),
                                format!("{{\"type\":\"assigned\",\"slot\":{},\"picoConnected\":{}}}", pb.slot, pb.pico_connected),
                            ));

                            st.players.insert(to, pa);
                            st.players.insert(from, pb);
                            println!("[Host] Swapped P{from} <-> P{to} (live)");
                        } else {
                            // Move to empty slot: release old loopback IP cleanly and bind new slot IP
                            let mut pa = st.players.remove(&from).unwrap();
                            pa.teco.update_state(PadState::default());
                            pa.teco.stop();

                            let new_teco = spawn_teco_for_slot(
                                &state,
                                to,
                                st.udp_port,
                                st.tcp_port,
                                st.pico_host.clone(),
                                Some(st.lan_ip),
                            );
                            pa.slot = to;
                            pa.pico_connected = false;
                            pa.pico_phase = "DISCOVERING";
                            pa.teco = new_teco;

                            notifications.push((
                                pa.ws.clone(),
                                format!("{{\"type\":\"assigned\",\"slot\":{to},\"picoConnected\":false}}"),
                            ));
                            st.players.insert(to, pa);
                            println!("[Host] Moved P{from} -> P{to}");
                        }

                        let players_msg =
                            format!("{{\"type\":\"players\",\"players\":{}}}", st.build_players_json());
                        let meta_msg = format!("{{\"type\":\"meta\",\"meta\":{}}}", st.build_meta_json());
                        st.broadcast_hosts(&players_msg);
                        st.broadcast_hosts(&meta_msg);
                    }

                    for (ws_s, msg) in notifications {
                        let _ = ws_s.send_text(&msg);
                    }
                }
                _ => {}
            }
        }

        if let Ok(mut st) = state.lock() {
            st.hosts.remove(&ws_id);
        }
        return;
    }

    // Player WebSocket session
    while let Ok(Some(text)) = reader.read_text() {
        match get_str(&text, "type").as_deref() {
            Some("hello") => {
                let pref = get_usize(&text, "preferredSlot");
                let client_id = get_str(&text, "clientId");
                let input_source = get_str(&text, "inputSource").unwrap_or_else(|| "touch".to_string());
                let device_label = get_str(&text, "deviceLabel").unwrap_or_else(|| "Web".to_string());

                let slot_opt = {
                    let mut st = state.lock().unwrap();
                    if let Some(existing) = st.find_slot_by_ws(ws_id) {
                        Some(existing)
                    } else if let Some(slot) = st.find_free_slot(pref) {
                        let teco_client = spawn_teco_for_slot(
                            &state,
                            slot,
                            st.udp_port,
                            st.tcp_port,
                            st.pico_host.clone(),
                            Some(st.lan_ip),
                        );

                        let now_ms = SystemTime::now()
                            .duration_since(UNIX_EPOCH)
                            .map(|d| d.as_millis())
                            .unwrap_or(0);

                        st.players.insert(
                            slot,
                            PlayerRecord {
                                slot,
                                id: client_id.unwrap_or_else(|| format!("p{slot}")),
                                input_source,
                                device_label,
                                muted: false,
                                pico_connected: false,
                                pico_phase: "DISCOVERING",
                                state: PadState::default(),
                                connected_at: now_ms,
                                ws: sender.clone(),
                                ws_id,
                                teco: teco_client,
                            },
                        );

                        let players_msg = format!("{{\"type\":\"players\",\"players\":{}}}", st.build_players_json());
                        st.broadcast_hosts(&players_msg);
                        Some(slot)
                    } else {
                        None
                    }
                };

                if let Some(slot) = slot_opt {
                    let msg = format!(
                        "{{\"type\":\"assigned\",\"slot\":{slot},\"picoConnected\":false}}"
                    );
                    let _ = sender.send_text(&msg);
                } else {
                    let msg = format!("{{\"type\":\"full\",\"maxPlayers\":{MAX_PLAYERS}}}");
                    let _ = sender.send_text(&msg);
                    sender.close();
                    break;
                }
            }
            Some("input") => {
                let src = get_str(&text, "src");
                let pad_state = match get_object(&text, "s") {
                    Some(obj) => PadState {
                        up: get_bool(obj, "up"),
                        down: get_bool(obj, "down"),
                        left: get_bool(obj, "left"),
                        right: get_bool(obj, "right"),
                        a: get_bool(obj, "a"),
                        b: get_bool(obj, "b"),
                        start: get_bool(obj, "start"),
                    },
                    None => continue,
                };

                let mut st = state.lock().unwrap();
                let slot = match st.find_slot_by_ws(ws_id) {
                    Some(s) => s,
                    None => continue,
                };
                let mut host_msg = None;
                if let Some(p) = st.players.get_mut(&slot) {
                    p.state = pad_state;
                    if let Some(s) = src {
                        p.input_source = s;
                    }
                    if !p.muted {
                        p.teco.update_state(pad_state);
                    }
                    host_msg = Some(format!(
                        "{{\"type\":\"input\",\"slot\":{},\"src\":{},\"state\":{}}}",
                        slot,
                        escape_json(&p.input_source),
                        pad_state.to_json()
                    ));
                }
                if let Some(msg) = host_msg {
                    st.broadcast_hosts(&msg);
                }
            }
            _ => {}
        }
    }

    // Cleanup on disconnect
    {
        let mut st = state.lock().unwrap();
        if let Some(slot) = st.find_slot_by_ws(ws_id) {
            if let Some(p) = st.players.remove(&slot) {
                p.teco.update_state(PadState::default());
                p.teco.stop();
            }
            let players_msg = format!("{{\"type\":\"players\",\"players\":{}}}", st.build_players_json());
            let meta_msg = format!("{{\"type\":\"meta\",\"meta\":{}}}", st.build_meta_json());
            st.broadcast_hosts(&players_msg);
            st.broadcast_hosts(&meta_msg);
        }
    }
}

fn open_browser(url: &str) {
    #[cfg(target_os = "windows")]
    {
        let _ = Command::new("rundll32")
            .args(["url.dll,FileProtocolHandler", url])
            .spawn();
    }
    #[cfg(target_os = "macos")]
    {
        let _ = Command::new("open").arg(url).spawn();
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        let _ = Command::new("xdg-open").arg(url).spawn();
    }
}

fn main() {
    let mut port: u16 = 8765;
    let mut udp_port: u16 = TECO_UDP_HOST_PORT;
    let mut tcp_port: u16 = TECO_TCP_HOST_PORT;
    let mut pico_host: Option<String> = None;
    let mut no_open = false;

    let args: Vec<String> = std::env::args().collect();
    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--port" | "-port" => {
                if i + 1 < args.len() {
                    if let Ok(v) = args[i + 1].parse() { port = v; }
                    i += 1;
                }
            }
            "--teco-udp" | "-teco-udp" => {
                if i + 1 < args.len() {
                    if let Ok(v) = args[i + 1].parse() { udp_port = v; }
                    i += 1;
                }
            }
            "--teco-tcp" | "-teco-tcp" => {
                if i + 1 < args.len() {
                    if let Ok(v) = args[i + 1].parse() { tcp_port = v; }
                    i += 1;
                }
            }
            "--pico-host" | "-pico-host" => {
                if i + 1 < args.len() {
                    pico_host = Some(args[i + 1].clone());
                    i += 1;
                }
            }
            "--no-open" | "-no-open" => {
                no_open = true;
            }
            _ => {}
        }
        i += 1;
    }

    let lan_ip = detect_primary_lan_ipv4();
    let state = Arc::new(Mutex::new(AppState {
        port,
        udp_port,
        tcp_port,
        pico_host,
        lan_ip,
        next_ws_id: 0,
        players: HashMap::new(),
        hosts: HashMap::new(),
    }));

    let bind_addr = format!("0.0.0.0:{port}");
    let listener = match TcpListener::bind(&bind_addr) {
        Ok(l) => l,
        Err(e) => {
            eprintln!("Failed to listen on {bind_addr}: {e}");
            std::process::exit(1);
        }
    };

    let host_url = format!("http://127.0.0.1:{port}/host");
    let ctrl_url = format!("http://{lan_ip}:{port}/");

    println!();
    println!("=======================================================");
    println!("  TecoWebBridge (Rust) — Native PICO PARK Web Bridge");
    println!("=======================================================");
    println!("  Host QR Page   : {host_url}");
    println!("  Gamepad URL    : {ctrl_url}");
    println!("  Native Teco    : UDP {udp_port} + TCP {tcp_port} (Auto-Discovery)");
    println!("=======================================================");
    println!("  Keep this window open while playing PICO PARK.");
    println!();

    if !no_open {
        let u = host_url.clone();
        thread::spawn(move || {
            thread::sleep(Duration::from_millis(350));
            open_browser(&u);
        });
    }

    for incoming in listener.incoming() {
        if let Ok(stream) = incoming {
            let st = Arc::clone(&state);
            thread::spawn(move || handle_connection(stream, st));
        }
    }
}
