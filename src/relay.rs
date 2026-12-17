// Relay WebSocket integrado en Rust (puerto fiel de relay/src/room.js + protocol.js)
// y puente WebSocket hacia hosts LAN o Cloudflare Workers (wss:// con Origin: https://vel.gg).

use std::collections::{HashMap, HashSet};
use std::io::ErrorKind;
use std::net::{IpAddr, TcpStream, UdpSocket};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tungstenite::client::IntoClientRequest;
use tungstenite::handshake::server::{ErrorResponse, Request, Response};
use tungstenite::http::HeaderValue;
use tungstenite::protocol::frame::coding::CloseCode;
use tungstenite::protocol::CloseFrame;
use tungstenite::stream::MaybeTlsStream;
use tungstenite::{accept_hdr, connect, Error as WsError, Message, WebSocket};

pub const PROTOCOL_VERSION: u8 = 3;
const MAX_GUESTS: u8 = 3;
const BATCH_VERSION: u8 = 1;
const KIND_PACKETS: u8 = 1;
const KIND_SEAT_PACKETS: u8 = 2;
const MAX_PACKET_BYTES: usize = 1264;
const MAX_BINARY_BYTES: usize = 65536;
const MAX_TEXT_BYTES: usize = 4096;

static NEXT_CONN_ID: AtomicU64 = AtomicU64::new(1);

struct GuestConn {
    conn_id: u64,
    guest_id: String,
    tx: Sender<Message>,
}

#[derive(Default)]
struct RoomState {
    host: Option<(u64, Sender<Message>)>,
    guests: HashMap<u8, GuestConn>,
    remembered_seats: HashMap<String, u8>,
}

#[derive(Default)]
pub struct RelayHub {
    rooms: Mutex<HashMap<String, RoomState>>,
}

impl RelayHub {
    pub fn new() -> Self {
        Self {
            rooms: Mutex::new(HashMap::new()),
        }
    }

    fn join_host(&self, room_id: &str, conn_id: u64, tx: Sender<Message>) -> Vec<u8> {
        let mut rooms = self.rooms.lock().unwrap();
        let room = rooms.entry(room_id.to_string()).or_default();

        if let Some((_, old_tx)) = room.host.replace((conn_id, tx.clone())) {
            let _ = old_tx.send(Message::from(r#"{"t":"error","code":"replaced"}"#.to_string()));
            let _ = old_tx.send(Message::Close(Some(CloseFrame {
                code: CloseCode::from(4001),
                reason: "Replaced by a new connection".into(),
            })));
        }

        let mut seats: Vec<u8> = room.guests.keys().copied().collect();
        seats.sort_unstable();

        for g in room.guests.values() {
            let _ = g.tx.send(Message::from(r#"{"t":"peer","present":true}"#.to_string()));
        }

        seats
    }

    fn join_guest(
        &self,
        room_id: &str,
        conn_id: u64,
        guest_id: &str,
        tx: Sender<Message>,
    ) -> Option<(u8, bool)> {
        let mut rooms = self.rooms.lock().unwrap();
        let room = rooms.entry(room_id.to_string()).or_default();

        // Si el mismo guest_id ya esta conectado, reemplazar su socket en el mismo asiento
        let mut existing_seat: Option<u8> = None;
        for (&s, g) in room.guests.iter() {
            if g.guest_id == guest_id {
                existing_seat = Some(s);
                break;
            }
        }
        if let Some(s) = existing_seat {
            if let Some(old) = room.guests.remove(&s) {
                let _ = old.tx.send(Message::from(r#"{"t":"error","code":"replaced"}"#.to_string()));
                let _ = old.tx.send(Message::Close(Some(CloseFrame {
                    code: CloseCode::from(4001),
                    reason: "Replaced by a new connection".into(),
                })));
            }
        }

        let taken: HashSet<u8> = room.guests.keys().copied().collect();
        let mut seat = room.remembered_seats.get(guest_id).copied().unwrap_or(0);
        if seat == 0 || taken.contains(&seat) {
            let reserved: HashSet<u8> = room.remembered_seats.values().copied().collect();
            let free: Vec<u8> = (1..=MAX_GUESTS).filter(|s| !taken.contains(s)).collect();
            seat = free
                .iter()
                .copied()
                .find(|s| !reserved.contains(s))
                .or_else(|| free.first().copied())
                .unwrap_or(0);
        }
        if seat == 0 {
            return None;
        }

        room.remembered_seats
            .retain(|id, &mut s| !(s == seat && id != guest_id));
        room.remembered_seats.insert(guest_id.to_string(), seat);

        room.guests.insert(
            seat,
            GuestConn {
                conn_id,
                guest_id: guest_id.to_string(),
                tx,
            },
        );

        let host_present = if let Some((_, ref host_tx)) = room.host {
            let msg = format!(r#"{{"t":"peer","seat":{},"present":true}}"#, seat);
            let _ = host_tx.send(Message::from(msg));
            true
        } else {
            false
        };

        Some((seat, host_present))
    }

    fn leave(&self, room_id: &str, conn_id: u64, is_host: bool, seat: u8) {
        let mut rooms = self.rooms.lock().unwrap();
        let Some(room) = rooms.get_mut(room_id) else {
            return;
        };

        if is_host {
            if room.host.as_ref().map(|(id, _)| *id) == Some(conn_id) {
                room.host = None;
                for g in room.guests.values() {
                    let _ = g.tx.send(Message::from(r#"{"t":"peer","present":false}"#.to_string()));
                }
            }
        } else if room.guests.get(&seat).map(|g| g.conn_id) == Some(conn_id) {
            room.guests.remove(&seat);
            if let Some((_, ref host_tx)) = room.host {
                let msg = format!(r#"{{"t":"peer","seat":{},"present":false}}"#, seat);
                let _ = host_tx.send(Message::from(msg));
            }
        }

        if room.host.is_none() && room.guests.is_empty() {
            rooms.remove(room_id);
        }
    }

    fn route_text(&self, room_id: &str, is_host: bool, seat: u8, payload: &str) {
        if payload.len() > MAX_TEXT_BYTES {
            return;
        }
        let rooms = self.rooms.lock().unwrap();
        let Some(room) = rooms.get(room_id) else {
            return;
        };

        if !is_host {
            if let Some((_, ref host_tx)) = room.host {
                if let Some(stamped) = inject_from_seat(payload, seat) {
                    let _ = host_tx.send(Message::from(stamped));
                }
            }
        } else if let Some(target_seat) = extract_to_seat(payload) {
            if let Some(g) = room.guests.get(&target_seat) {
                let _ = g.tx.send(Message::from(payload.to_string()));
            }
        } else {
            for g in room.guests.values() {
                let _ = g.tx.send(Message::from(payload.to_string()));
            }
        }
    }

    fn route_binary(&self, room_id: &str, is_host: bool, seat: u8, payload: &[u8]) {
        if payload.len() > MAX_BINARY_BYTES {
            return;
        }
        let rooms = self.rooms.lock().unwrap();
        let Some(room) = rooms.get(room_id) else {
            return;
        };

        if !is_host {
            if let Some((_, ref host_tx)) = room.host {
                if let Some(packets) = decode_packets(payload) {
                    let items: Vec<(u8, &[u8])> = packets.into_iter().map(|p| (seat, p)).collect();
                    if let Some(encoded) = encode_seat_packets(&items) {
                        let _ = host_tx.send(Message::from(encoded));
                    }
                }
            }
        } else if let Some(items) = decode_seat_packets(payload) {
            let mut per_seat: HashMap<u8, Vec<&[u8]>> = HashMap::new();
            for (s, pkt) in items {
                per_seat.entry(s).or_default().push(pkt);
            }
            for (s, pkts) in per_seat {
                if let Some(g) = room.guests.get(&s) {
                    if let Some(encoded) = encode_packets(&pkts) {
                        let _ = g.tx.send(Message::from(encoded));
                    }
                }
            }
        }
    }
}

pub fn handle_ws_connection(
    stream: TcpStream,
    hub: Arc<RelayHub>,
    remote_target: Option<String>,
) {
    let _ = stream.set_nodelay(true);
    let mut captured_uri = String::new();

    let ws_res = accept_hdr(stream, |req: &Request, resp: Response| -> Result<Response, ErrorResponse> {
        captured_uri = req.uri().to_string();
        Ok(resp)
    });

    let mut ws = match ws_res {
        Ok(w) => w,
        Err(e) => {
            eprintln!("[WS] Error en handshake: {}", e);
            return;
        }
    };

    // Si hay un relay remoto configurado (invitado LAN o Cloudflare Worker), hacer puente transparente
    if let Some(base) = remote_target {
        if !base.trim().is_empty() {
            run_ws_bridge(ws, &base, &captured_uri);
            return;
        }
    }

    // Modo Relay LAN local integrado
    let Some((room_id, role, guest_id)) = parse_room_uri(&captured_uri) else {
        let _ = ws.close(Some(CloseFrame {
            code: CloseCode::from(4003),
            reason: "Invalid room request".into(),
        }));
        let _ = ws.flush();
        return;
    };

    let conn_id = NEXT_CONN_ID.fetch_add(1, Ordering::Relaxed);
    let (tx, rx): (Sender<Message>, Receiver<Message>) = mpsc::channel();
    let is_host = role == "host";

    let seat = if is_host {
        let guests = hub.join_host(&room_id, conn_id, tx.clone());
        let list: Vec<String> = guests.iter().map(|s| s.to_string()).collect();
        let welcome = format!(
            r#"{{"t":"welcome","v":{},"role":"host","guests":[{}]}}"#,
            PROTOCOL_VERSION,
            list.join(",")
        );
        let _ = tx.send(Message::from(welcome));
        println!("[LAN RELAY] Host conectado a sala '{}'", room_id);
        0u8
    } else {
        if guest_id.is_empty() {
            let _ = ws.close(Some(CloseFrame {
                code: CloseCode::from(4003),
                reason: "Missing guest id".into(),
            }));
            let _ = ws.flush();
            return;
        }
        match hub.join_guest(&room_id, conn_id, &guest_id, tx.clone()) {
            Some((s, host_present)) => {
                let welcome = format!(
                    r#"{{"t":"welcome","v":{},"role":"guest","seat":{},"peer":{}}}"#,
                    PROTOCOL_VERSION, s, host_present
                );
                let _ = tx.send(Message::from(welcome));
                println!("[LAN RELAY] Invitado (asiento {}) conectado a sala '{}'", s, room_id);
                s
            }
            None => {
                let _ = ws.send(Message::from(r#"{"t":"error","code":"room_full"}"#.to_string()));
                let _ = ws.close(Some(CloseFrame {
                    code: CloseCode::from(4004),
                    reason: "Room full".into(),
                }));
                let _ = ws.flush();
                return;
            }
        }
    };

    let _ = ws.get_ref().set_read_timeout(Some(Duration::from_millis(2)));

    loop {
        // 1. Vaciar cola de mensajes salientes hacia este cliente
        let mut closed_by_hub = false;
        while let Ok(out_msg) = rx.try_recv() {
            if matches!(out_msg, Message::Close(_)) {
                let _ = ws.send(out_msg);
                closed_by_hub = true;
                break;
            }
            if ws.send(out_msg).is_err() {
                closed_by_hub = true;
                break;
            }
        }
        if closed_by_hub {
            break;
        }

        // 2. Leer siguiente frame entrante (timeout corto de 2 ms para full-duplex fluido)
        match ws.read() {
            Ok(Message::Text(txt)) => {
                let s: &str = txt.as_ref();
                hub.route_text(&room_id, is_host, seat, s);
            }
            Ok(Message::Binary(bin)) => {
                let data: &[u8] = bin.as_ref();
                hub.route_binary(&room_id, is_host, seat, data);
            }
            Ok(Message::Ping(p)) => {
                let _ = ws.send(Message::Pong(p));
            }
            Ok(Message::Pong(_)) => {}
            Ok(Message::Close(_)) => break,
            Ok(_) => {}
            Err(WsError::Io(ref e))
                if e.kind() == ErrorKind::WouldBlock || e.kind() == ErrorKind::TimedOut =>
            {
                continue;
            }
            Err(_) => break,
        }
    }

    hub.leave(&room_id, conn_id, is_host, seat);
    if is_host {
        println!("[LAN RELAY] Host desconectado de sala '{}'", room_id);
    } else {
        println!("[LAN RELAY] Invitado (asiento {}) salio de sala '{}'", seat, room_id);
    }
}

fn run_ws_bridge(mut local_ws: WebSocket<TcpStream>, remote_base: &str, uri: &str) {
    let upstream_url = build_upstream_ws_url(remote_base, uri);
    println!("[BRIDGE] Conectando WebSocket a {}", upstream_url);

    let mut req = match upstream_url.as_str().into_client_request() {
        Ok(r) => r,
        Err(e) => {
            eprintln!("[BRIDGE] URL invalida '{}': {}", upstream_url, e);
            let _ = local_ws.close(Some(CloseFrame {
                code: CloseCode::from(4003),
                reason: "Invalid relay URL".into(),
            }));
            let _ = local_ws.flush();
            return;
        }
    };

    // Cloudflare Workers exige Origin: https://vel.gg (ALLOWED_ORIGINS)
    if upstream_url.starts_with("wss://") {
        req.headers_mut()
            .insert("Origin", HeaderValue::from_static("https://vel.gg"));
    }

    let (mut remote_ws, _) = match connect(req) {
        Ok(pair) => pair,
        Err(e) => {
            eprintln!("[BRIDGE] No se pudo conectar a {}: {}", upstream_url, e);
            let _ = local_ws.close(Some(CloseFrame {
                code: CloseCode::from(4003),
                reason: "Could not reach relay".into(),
            }));
            let _ = local_ws.flush();
            return;
        }
    };

    let _ = local_ws
        .get_ref()
        .set_read_timeout(Some(Duration::from_millis(2)));
    configure_maybe_tls_stream(remote_ws.get_ref());

    loop {
        // Local -> Remoto
        match local_ws.read() {
            Ok(msg) => {
                let is_close = matches!(msg, Message::Close(_));
                if remote_ws.send(msg).is_err() || is_close {
                    break;
                }
            }
            Err(WsError::Io(ref e))
                if e.kind() == ErrorKind::WouldBlock || e.kind() == ErrorKind::TimedOut => {}
            Err(_) => break,
        }

        // Remoto -> Local
        match remote_ws.read() {
            Ok(msg) => {
                let is_close = matches!(msg, Message::Close(_));
                if local_ws.send(msg).is_err() || is_close {
                    break;
                }
            }
            Err(WsError::Io(ref e))
                if e.kind() == ErrorKind::WouldBlock || e.kind() == ErrorKind::TimedOut => {}
            Err(_) => break,
        }
    }
}

fn configure_maybe_tls_stream(stream: &MaybeTlsStream<TcpStream>) {
    let timeout = Some(Duration::from_millis(2));
    match stream {
        MaybeTlsStream::Plain(s) => {
            let _ = s.set_nodelay(true);
            let _ = s.set_read_timeout(timeout);
        }
        MaybeTlsStream::NativeTls(s) => {
            let _ = s.get_ref().set_nodelay(true);
            let _ = s.get_ref().set_read_timeout(timeout);
        }
        _ => {}
    }
}

fn build_upstream_ws_url(base: &str, uri: &str) -> String {
    let trimmed = base.trim().trim_end_matches('/');
    let ws_base = if let Some(rest) = trimmed.strip_prefix("https://") {
        format!("wss://{}", rest)
    } else if let Some(rest) = trimmed.strip_prefix("http://") {
        format!("ws://{}", rest)
    } else if trimmed.starts_with("ws://") || trimmed.starts_with("wss://") {
        trimmed.to_string()
    } else {
        format!("ws://{}", trimmed)
    };
    if uri.starts_with('/') {
        format!("{}{}", ws_base, uri)
    } else {
        format!("{}/{}", ws_base, uri)
    }
}

fn parse_room_uri(uri: &str) -> Option<(String, String, String)> {
    let (path, query) = match uri.split_once('?') {
        Some((p, q)) => (p, q),
        None => (uri, ""),
    };
    let room = path.strip_prefix("/v1/rooms/")?;
    if room.is_empty() || room.contains('/') {
        return None;
    }

    let mut role = String::new();
    let mut guest_id = String::new();
    for kv in query.split('&') {
        if let Some((k, v)) = kv.split_once('=') {
            if k == "role" {
                role = v.to_string();
            } else if k == "id" {
                guest_id = v.to_string();
            }
        }
    }
    if role != "host" && role != "guest" {
        return None;
    }
    Some((room.to_string(), role, guest_id))
}

// =============================================================================
// Codificacion binaria y enrutamiento JSON (compatible 100% con protocol.js)
// =============================================================================

fn decode_packets(data: &[u8]) -> Option<Vec<&[u8]>> {
    if data.len() < 4 || data[0] != BATCH_VERSION || data[1] != KIND_PACKETS {
        return None;
    }
    let count = u16::from_le_bytes([data[2], data[3]]) as usize;
    let mut out = Vec::with_capacity(count);
    let mut at = 4usize;
    for _ in 0..count {
        if at + 2 > data.len() {
            return None;
        }
        let len = u16::from_le_bytes([data[at], data[at + 1]]) as usize;
        at += 2;
        if len > MAX_PACKET_BYTES || at + len > data.len() {
            return None;
        }
        out.push(&data[at..at + len]);
        at += len;
    }
    if at == data.len() { Some(out) } else { None }
}

fn decode_seat_packets(data: &[u8]) -> Option<Vec<(u8, &[u8])>> {
    if data.len() < 4 || data[0] != BATCH_VERSION || data[1] != KIND_SEAT_PACKETS {
        return None;
    }
    let count = u16::from_le_bytes([data[2], data[3]]) as usize;
    let mut out = Vec::with_capacity(count);
    let mut at = 4usize;
    for _ in 0..count {
        if at + 3 > data.len() {
            return None;
        }
        let seat = data[at];
        if seat < 1 || seat > MAX_GUESTS {
            return None;
        }
        let len = u16::from_le_bytes([data[at + 1], data[at + 2]]) as usize;
        at += 3;
        if len > MAX_PACKET_BYTES || at + len > data.len() {
            return None;
        }
        out.push((seat, &data[at..at + len]));
        at += len;
    }
    if at == data.len() { Some(out) } else { None }
}

fn encode_packets(packets: &[&[u8]]) -> Option<Vec<u8>> {
    if packets.len() > u16::MAX as usize {
        return None;
    }
    let total: usize = 4 + packets.iter().map(|p| 2 + p.len()).sum::<usize>();
    if total > MAX_BINARY_BYTES {
        return None;
    }
    let mut out = Vec::with_capacity(total);
    out.push(BATCH_VERSION);
    out.push(KIND_PACKETS);
    out.extend_from_slice(&(packets.len() as u16).to_le_bytes());
    for p in packets {
        out.extend_from_slice(&(p.len() as u16).to_le_bytes());
        out.extend_from_slice(p);
    }
    Some(out)
}

fn encode_seat_packets(items: &[(u8, &[u8])]) -> Option<Vec<u8>> {
    if items.len() > u16::MAX as usize {
        return None;
    }
    let total: usize = 4 + items.iter().map(|(_, p)| 3 + p.len()).sum::<usize>();
    if total > MAX_BINARY_BYTES {
        return None;
    }
    let mut out = Vec::with_capacity(total);
    out.push(BATCH_VERSION);
    out.push(KIND_SEAT_PACKETS);
    out.extend_from_slice(&(items.len() as u16).to_le_bytes());
    for (seat, p) in items {
        out.push(*seat);
        out.extend_from_slice(&(p.len() as u16).to_le_bytes());
        out.extend_from_slice(p);
    }
    Some(out)
}

fn inject_from_seat(json_str: &str, seat: u8) -> Option<String> {
    let t = json_str.trim();
    if !t.starts_with('{') || !t.ends_with('}') {
        return None;
    }
    let inner = t[1..t.len() - 1].trim();
    if inner.is_empty() {
        Some(format!(r#"{{"from":{}}}"#, seat))
    } else {
        Some(format!(r#"{{{},"from":{}}}"#, inner, seat))
    }
}

fn extract_to_seat(json_str: &str) -> Option<u8> {
    // Busca "to":<n> en mensajes de control enviados por el host
    let key = "\"to\"";
    let mut rest = json_str;
    while let Some(pos) = rest.find(key) {
        let after = rest[pos + key.len()..].trim_start();
        if let Some(after_colon) = after.strip_prefix(':') {
            let val = after_colon.trim_start();
            let digits: String = val.chars().take_while(|c| c.is_ascii_digit()).collect();
            if !digits.is_empty() {
                if let Ok(seat) = digits.parse::<u8>() {
                    if (1..=MAX_GUESTS).contains(&seat) {
                        return Some(seat);
                    }
                }
            }
        }
        rest = &rest[pos + key.len()..];
    }
    None
}

// =============================================================================
// Deteccion de IP local (LAN / Tailscale / ZeroTier) sin trafico de red
// =============================================================================

pub fn detect_local_ips() -> Vec<String> {
    let mut found = Vec::new();
    let probes = ["192.168.1.1:80", "10.0.0.1:80", "172.16.0.1:80", "8.8.8.8:80"];
    for target in &probes {
        if let Ok(sock) = UdpSocket::bind("0.0.0.0:0") {
            if sock.connect(target).is_ok() {
                if let Ok(addr) = sock.local_addr() {
                    if let IpAddr::V4(v4) = addr.ip() {
                        if !v4.is_loopback() && !v4.is_unspecified() {
                            let s = v4.to_string();
                            if !found.contains(&s) {
                                found.push(s);
                            }
                        }
                    }
                }
            }
        }
    }
    found
}
