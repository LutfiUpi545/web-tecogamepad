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
const ASSET_FAVICON_ICO: &[u8] = include_bytes!("../../public/favicon.ico");
const ASSET_ICON_192: &[u8] = include_bytes!("../../public/icon-192.png");
const ASSET_ICON_512: &[u8] = include_bytes!("../../public/icon-512.png");
const ASSET_MANIFEST: &[u8] = include_bytes!("../../public/manifest.webmanifest");
const ASSET_SW_JS: &[u8] = include_bytes!("../../public/sw.js");

struct PlayerRecord {
    slot: usize,
    id: String,
    input_source: String,
    device_label: String,
    muted: bool,
    state: PadState,
    connected_at: u128,
    ws: WsSender,
    ws_id: u64,
}

struct AppState {
    port: u16,
    udp_port: u16,
    tcp_port: u16,
    pico_host: Option<String>,
    lan_ip: Ipv4Addr,
    lan_addresses: Vec<(String, Ipv4Addr)>,
    reserved_slots: usize,
    next_ws_id: u64,
    teco_pool: HashMap<usize, TecoNativeClient>,
    players: HashMap<usize, PlayerRecord>,
    hosts: HashMap<u64, WsSender>,
}

impl AppState {
    fn slot_pico_status(&self, slot: usize) -> (bool, &'static str) {
        if let Some(c) = self.teco_pool.get(&slot) {
            let st = c.status();
            (st.connected, st.phase)
        } else {
            (false, "OFF")
        }
    }

    fn build_meta_json(&self) -> String {
        let ip_str = self.lan_ip.to_string();
        let ctrl_url = format!("http://{ip_str}:{}/", self.port);
        let host_url = format!("http://127.0.0.1:{}/host", self.port);

        let mut ready_count = 0usize;
        let mut discovered_host = String::new();
        let mut pool_ready = Vec::new();
        for s in 1..=MAX_PLAYERS {
            if let Some(c) = self.teco_pool.get(&s) {
                let st = c.status();
                if st.connected {
                    ready_count += 1;
                    pool_ready.push(s.to_string());
                }
                if !st.host_address.is_empty() && discovered_host.is_empty() {
                    discovered_host = st.host_address;
                }
            }
        }

        let disc_json = if discovered_host.is_empty() {
            "null".to_string()
        } else {
            escape_json(&discovered_host)
        };

        let addrs_json: Vec<String> = self
            .lan_addresses
            .iter()
            .map(|(name, ip)| {
                format!(
                    "{{\"name\":{},\"address\":{}}}",
                    escape_json(name),
                    escape_json(&ip.to_string())
                )
            })
            .collect();

        format!(
            concat!(
                "{{\"port\":{},\"primaryIp\":{},",
                "\"addresses\":[{}],",
                "\"controllerUrl\":{},\"hostUrl\":{},\"maxPlayers\":{},",
                "\"reservedSlots\":{},\"poolReadySlots\":[{}],",
                "\"virtualBridgeConnected\":false,",
                "\"tecoNative\":{{\"enabled\":true,\"udpHostPort\":{},\"tcpHostPort\":{},\"discoveredHost\":{},\"readyCount\":{}}}}}"
            ),
            self.port,
            escape_json(&ip_str),
            addrs_json.join(","),
            escape_json(&ctrl_url),
            escape_json(&host_url),
            MAX_PLAYERS,
            self.reserved_slots,
            pool_ready.join(","),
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
                let (pico_connected, pico_phase) = self.slot_pico_status(slot);
                items.push(format!(
                    "{{\"slot\":{},\"id\":{},\"inputSource\":{},\"deviceLabel\":{},\"muted\":{},\"picoConnected\":{},\"picoPhase\":{},\"state\":{},\"connectedAt\":{}}}",
                    p.slot,
                    escape_json(&p.id),
                    escape_json(&p.input_source),
                    escape_json(&p.device_label),
                    p.muted,
                    pico_connected,
                    escape_json(pico_phase),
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
        let min_slot = (self.reserved_slots + 1).min(MAX_PLAYERS);
        if let Some(s) = preferred {
            if s >= min_slot && s <= MAX_PLAYERS && !self.players.contains_key(&s) {
                return Some(s);
            }
        }
        if let Some(s) = (min_slot..=MAX_PLAYERS).find(|s| !self.players.contains_key(s)) {
            return Some(s);
        }
        (1..=MAX_PLAYERS).find(|s| !self.players.contains_key(s))
    }

    fn find_slot_by_ws(&self, ws_id: u64) -> Option<usize> {
        self.players.values().find(|p| p.ws_id == ws_id).map(|p| p.slot)
    }

    fn sync_slot_output(&self, slot: usize) {
        if let Some(client) = self.teco_pool.get(&slot) {
            let state = match self.players.get(&slot) {
                Some(p) if !p.muted => p.state,
                _ => PadState::default(),
            };
            client.update_state(state);
        }
    }
}

fn sync_teco_pool(state: &Arc<Mutex<AppState>>, st: &mut AppState) {
    let max_player_slot = st.players.keys().copied().max().unwrap_or(0);
    let needed = st.reserved_slots.max(max_player_slot).min(MAX_PLAYERS);

    // Ensure contiguous 1..=needed TecoGamePad connections exist in strict sequential order!
    // Empty/reserved slots below active phones stay connected as silent placeholders (key=0)
    // so PICO PARK assigns Slot N to Character #N instead of colliding with Keyboard P1/P2.
    for s in 1..=needed {
        if !st.teco_pool.contains_key(&s) {
            let prev_ready = if s > 1 {
                st.teco_pool.get(&(s - 1)).map(|c| c.ready_flag())
            } else {
                None
            };
            let client = spawn_teco_for_slot(
                state,
                s,
                st.udp_port,
                st.tcp_port,
                st.pico_host.clone(),
                Some(st.lan_ip),
                prev_ready,
            );
            st.teco_pool.insert(s, client);
        }
        st.sync_slot_output(s);
    }

    // Stop any trailing unused pool slots above `needed`
    let extra: Vec<usize> = st.teco_pool.keys().copied().filter(|&s| s > needed).collect();
    for s in extra {
        if let Some(c) = st.teco_pool.remove(&s) {
            c.update_state(PadState::default());
            c.stop();
        }
    }
}

fn spawn_teco_for_slot(
    state: &Arc<Mutex<AppState>>,
    slot: usize,
    udp_port: u16,
    tcp_port: u16,
    pico_host: Option<String>,
    lan_ip: Option<Ipv4Addr>,
    prev_ready: Option<Arc<std::sync::atomic::AtomicBool>>,
) -> TecoNativeClient {
    let state_cb = Arc::clone(state);
    TecoNativeClient::spawn(slot, udp_port, tcp_port, pico_host, lan_ip, prev_ready, move |slot_st| {
        let s = state_cb.lock().unwrap();
        if let Some(p) = s.players.get(&slot) {
            let msg = format!(
                "{{\"type\":\"pico_status\",\"connected\":{},\"phase\":{}}}",
                slot_st.connected,
                escape_json(slot_st.phase)
            );
            let _ = p.ws.send_text(&msg);
        }
        let meta_msg = format!("{{\"type\":\"meta\",\"meta\":{}}}", s.build_meta_json());
        let players_msg = format!("{{\"type\":\"players\",\"players\":{}}}", s.build_players_json());
        s.broadcast_hosts(&meta_msg);
        s.broadcast_hosts(&players_msg);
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

fn is_usable_lan_ip(ip: Ipv4Addr) -> bool {
    let o = ip.octets();
    !ip.is_loopback() && !ip.is_unspecified() && !(o[0] == 169 && o[1] == 254)
}

fn lan_ip_priority(ip: Ipv4Addr, primary: Ipv4Addr) -> u8 {
    if ip == primary {
        return 0;
    }
    let o = ip.octets();
    if o[0] == 192 && o[1] == 168 {
        1
    } else if o[0] == 10 {
        2
    } else if o[0] == 172 && (16..=31).contains(&o[1]) {
        3
    } else {
        4
    }
}

fn detect_all_lan_ipv4s(primary: Ipv4Addr) -> Vec<(String, Ipv4Addr)> {
    let mut found: Vec<(String, Ipv4Addr)> = Vec::new();
    let mut push_unique = |label: String, ip: Ipv4Addr| {
        if !is_usable_lan_ip(ip) {
            return;
        }
        if let Some(existing) = found.iter_mut().find(|(_, x)| *x == ip) {
            if existing.0 == "LAN" && !label.is_empty() && label != "LAN" {
                existing.0 = label;
            }
        } else {
            found.push((label, ip));
        }
    };

    if is_usable_lan_ip(primary) {
        push_unique("LAN".to_string(), primary);
    }

    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        if let Ok(out) = Command::new("ipconfig").creation_flags(CREATE_NO_WINDOW).output() {
            let text = String::from_utf8_lossy(&out.stdout);
            let mut adapter = String::from("LAN");
            for line in text.lines() {
                let trimmed = line.trim();
                if !line.starts_with(' ') && !line.starts_with('\t') && trimmed.ends_with(':') {
                    let clean = trimmed
                        .trim_end_matches(':')
                        .replace("Wireless LAN adapter ", "")
                        .replace("Ethernet adapter ", "");
                    if !clean.is_empty() {
                        adapter = clean;
                    }
                } else if trimmed.contains("IPv4") || trimmed.contains("IP Address") {
                    if let Some((_, rhs)) = trimmed.split_once(':') {
                        let ip_tok = rhs.trim().split('(').next().unwrap_or("").trim();
                        if let Ok(ip) = ip_tok.parse::<Ipv4Addr>() {
                            push_unique(adapter.clone(), ip);
                        }
                    }
                }
            }
        }
    }

    #[cfg(target_os = "linux")]
    {
        if let Ok(out) = Command::new("ip")
            .args(["-o", "-4", "addr", "show", "up", "scope", "global"])
            .output()
        {
            let text = String::from_utf8_lossy(&out.stdout);
            for line in text.lines() {
                let parts: Vec<&str> = line.split_whitespace().collect();
                if parts.len() >= 4 {
                    let iface = parts[1].to_string();
                    if let Some(ip_str) = parts[3].split('/').next() {
                        if let Ok(ip) = ip_str.parse::<Ipv4Addr>() {
                            push_unique(iface, ip);
                        }
                    }
                }
            }
        }
    }

    #[cfg(target_os = "macos")]
    {
        if let Ok(out) = Command::new("ifconfig").output() {
            let text = String::from_utf8_lossy(&out.stdout);
            let mut iface = String::from("LAN");
            for line in text.lines() {
                if !line.starts_with(' ') && !line.starts_with('\t') {
                    if let Some((name, _)) = line.split_once(':') {
                        iface = name.trim().to_string();
                    }
                } else if let Some(rest) = line.trim().strip_prefix("inet ") {
                    if let Some(ip_tok) = rest.split_whitespace().next() {
                        if let Ok(ip) = ip_tok.parse::<Ipv4Addr>() {
                            push_unique(iface.clone(), ip);
                        }
                    }
                }
            }
        }
    }

    if found.is_empty() {
        found.push(("localhost".to_string(), Ipv4Addr::LOCALHOST));
    } else {
        found.sort_by_key(|(_, ip)| lan_ip_priority(*ip, primary));
    }
    found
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
        "/" | "/index.html" => write_http_response(&mut s, "200 OK", "text/html; charset=utf-8", "no-store", ASSET_INDEX_HTML),
        "/styles.css" => write_http_response(&mut s, "200 OK", "text/css; charset=utf-8", "no-store", ASSET_STYLES_CSS),
        "/controller.js" => write_http_response(&mut s, "200 OK", "application/javascript; charset=utf-8", "no-store", ASSET_CONTROLLER_JS),
        "/host" | "/host/" | "/host.html" => write_http_response(&mut s, "200 OK", "text/html; charset=utf-8", "no-store", ASSET_HOST_HTML),
        "/host.css" => write_http_response(&mut s, "200 OK", "text/css; charset=utf-8", "no-store", ASSET_HOST_CSS),
        "/host.js" => write_http_response(&mut s, "200 OK", "application/javascript; charset=utf-8", "no-store", ASSET_HOST_JS),
        "/icon.svg" => write_http_response(&mut s, "200 OK", "image/svg+xml", "public, max-age=86400", ASSET_ICON_SVG),
        "/favicon.ico" => write_http_response(&mut s, "200 OK", "image/x-icon", "public, max-age=86400", ASSET_FAVICON_ICO),
        "/icon-192.png" => write_http_response(&mut s, "200 OK", "image/png", "public, max-age=86400", ASSET_ICON_192),
        "/icon-512.png" => write_http_response(&mut s, "200 OK", "image/png", "public, max-age=86400", ASSET_ICON_512),
        "/manifest.webmanifest" => write_http_response(&mut s, "200 OK", "application/manifest+json", "no-cache", ASSET_MANIFEST),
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
                                if let Some(c) = st.teco_pool.get(&slot) {
                                    c.update_state(PadState::default());
                                }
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
                            st.sync_slot_output(slot);
                            let players_msg =
                                format!("{{\"type\":\"players\",\"players\":{}}}", st.build_players_json());
                            st.broadcast_hosts(&players_msg);
                            println!("[Host] P{slot} {}", if muted { "muted" } else { "unmuted" });
                        }
                    }
                }
                Some("reserve") => {
                    let count = match get_usize(&text, "count") {
                        Some(v) if v <= 6 => v,
                        _ => continue,
                    };
                    let mut notifications: Vec<(WsSender, String)> = Vec::new();
                    {
                        let mut st = state.lock().unwrap();
                        st.reserved_slots = count;

                        // Automatically bump any phones currently inside 1..=count to free slots > count
                        let to_bump: Vec<usize> = (1..=count)
                            .filter(|s| st.players.contains_key(s))
                            .collect();
                        for old_slot in to_bump {
                            if let Some(new_slot) = ((count + 1)..=MAX_PLAYERS)
                                .find(|s| !st.players.contains_key(s))
                            {
                                let mut p = st.players.remove(&old_slot).unwrap();
                                p.slot = new_slot;
                                st.players.insert(new_slot, p);
                            }
                        }

                        sync_teco_pool(&state, &mut st);

                        for (&slot, p) in &st.players {
                            let (pico_connected, _) = st.slot_pico_status(slot);
                            notifications.push((
                                p.ws.clone(),
                                format!("{{\"type\":\"assigned\",\"slot\":{slot},\"picoConnected\":{pico_connected}}}"),
                            ));
                        }

                        let players_msg =
                            format!("{{\"type\":\"players\",\"players\":{}}}", st.build_players_json());
                        let meta_msg = format!("{{\"type\":\"meta\",\"meta\":{}}}", st.build_meta_json());
                        st.broadcast_hosts(&players_msg);
                        st.broadcast_hosts(&meta_msg);
                        println!("[Host] Reserved P1..P{count} for Laptop (silent placeholder slots active)");
                    }
                    for (ws_s, msg) in notifications {
                        let _ = ws_s.send_text(&msg);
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
                            // Live swap: keep all active PICO PARK sessions untouched and swap phone routing!
                            let mut pa = st.players.remove(&from).unwrap();
                            let mut pb = st.players.remove(&to).unwrap();
                            pa.slot = to;
                            pb.slot = from;
                            st.players.insert(to, pa);
                            st.players.insert(from, pb);
                            sync_teco_pool(&state, &mut st);

                            for slot in [to, from] {
                                if let Some(p) = st.players.get(&slot) {
                                    let (pico_connected, _) = st.slot_pico_status(slot);
                                    notifications.push((
                                        p.ws.clone(),
                                        format!("{{\"type\":\"assigned\",\"slot\":{slot},\"picoConnected\":{pico_connected}}}"),
                                    ));
                                }
                            }
                            println!("[Host] Swapped P{from} <-> P{to} (live)");
                        } else {
                            // Move to empty slot: keep lower slots alive as silent placeholders (key=0)
                            // so PICO PARK truly maps Slot `to` to Character #`to`!
                            let mut pa = st.players.remove(&from).unwrap();
                            pa.slot = to;
                            st.players.insert(to, pa);
                            sync_teco_pool(&state, &mut st);

                            if let Some(p) = st.players.get(&to) {
                                let (pico_connected, _) = st.slot_pico_status(to);
                                notifications.push((
                                    p.ws.clone(),
                                    format!("{{\"type\":\"assigned\",\"slot\":{to},\"picoConnected\":{pico_connected}}}"),
                                ));
                            }
                            println!("[Host] Moved P{from} -> P{to} (placeholders active for 1..P{})", to.saturating_sub(1));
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

                let assigned = {
                    let mut st = state.lock().unwrap();
                    if let Some(existing) = st.find_slot_by_ws(ws_id) {
                        let (pico_connected, _) = st.slot_pico_status(existing);
                        Some((existing, pico_connected))
                    } else if let Some(slot) = st.find_free_slot(pref) {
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
                                state: PadState::default(),
                                connected_at: now_ms,
                                ws: sender.clone(),
                                ws_id,
                            },
                        );

                        sync_teco_pool(&state, &mut st);
                        let (pico_connected, _) = st.slot_pico_status(slot);
                        let players_msg = format!("{{\"type\":\"players\",\"players\":{}}}", st.build_players_json());
                        let meta_msg = format!("{{\"type\":\"meta\",\"meta\":{}}}", st.build_meta_json());
                        st.broadcast_hosts(&players_msg);
                        st.broadcast_hosts(&meta_msg);
                        Some((slot, pico_connected))
                    } else {
                        None
                    }
                };

                if let Some((slot, pico_connected)) = assigned {
                    let msg = format!(
                        "{{\"type\":\"assigned\",\"slot\":{slot},\"picoConnected\":{pico_connected}}}"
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
                    host_msg = Some(format!(
                        "{{\"type\":\"input\",\"slot\":{},\"src\":{},\"state\":{}}}",
                        slot,
                        escape_json(&p.input_source),
                        pad_state.to_json()
                    ));
                }
                st.sync_slot_output(slot);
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
            st.players.remove(&slot);
            sync_teco_pool(&state, &mut st);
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
    let mut reserved_slots: usize = 0;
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
            "--reserve" | "-reserve" => {
                if i + 1 < args.len() {
                    if let Ok(v) = args[i + 1].parse::<usize>() {
                        reserved_slots = v.min(6);
                    }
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

    let primary_ip = detect_primary_lan_ipv4();
    let lan_addresses = detect_all_lan_ipv4s(primary_ip);
    let lan_ip = lan_addresses.first().map(|(_, ip)| *ip).unwrap_or(primary_ip);

    let mut bound_listener: Option<(u16, TcpListener)> = None;
    for offset in 0..=10u16 {
        let candidate = port.saturating_add(offset);
        if let Ok(l) = TcpListener::bind(format!("0.0.0.0:{candidate}")) {
            bound_listener = Some((candidate, l));
            break;
        }
    }
    let (port, listener) = match bound_listener {
        Some(pair) => pair,
        None => {
            eprintln!("Failed to listen on ports {port}..={}", port.saturating_add(10));
            std::process::exit(1);
        }
    };

    let state = Arc::new(Mutex::new(AppState {
        port,
        udp_port,
        tcp_port,
        pico_host,
        lan_ip,
        lan_addresses: lan_addresses.clone(),
        reserved_slots,
        next_ws_id: 0,
        teco_pool: HashMap::new(),
        players: HashMap::new(),
        hosts: HashMap::new(),
    }));

    if reserved_slots > 0 {
        let mut st = state.lock().unwrap();
        sync_teco_pool(&state, &mut st);
    }

    let host_url = format!("http://127.0.0.1:{port}/host");
    let ctrl_url = format!("http://{lan_ip}:{port}/");

    println!();
    println!("=======================================================");
    println!("  TecoWebBridge v1.3.0 (Rust) — PICO PARK Web Bridge");
    println!("=======================================================");
    println!("  Host QR Page   : {host_url}");
    println!("  Gamepad URL    : {ctrl_url}");
    if lan_addresses.len() > 1 {
        let extras: Vec<String> = lan_addresses
            .iter()
            .skip(1)
            .map(|(n, ip)| format!("{n}: http://{ip}:{port}/"))
            .collect();
        println!("  Other LAN IPs  : {}", extras.join(" | "));
    }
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
