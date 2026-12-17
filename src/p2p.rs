// Señalización WebRTC P2P local sin servidor externo para el cooperativo nativo de vel.gg/bsz
// --------------------------------------------------------------------------------------------
// Implementa el contrato exacto de /bsz/rooms y /bsz/rooms/:code/socket que espera net.js
// (rtcTransport), pero en lugar de usar un servidor en la nube, captura la Oferta/Respuesta SDP
// y los candidatos ICE STUN localmente para que Host e Invitados los intercambien directo.

use std::collections::HashMap;
use std::io::ErrorKind;
use std::net::TcpStream;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use tungstenite::handshake::server::{ErrorResponse, Request, Response};
use tungstenite::protocol::frame::coding::CloseCode;
use tungstenite::protocol::CloseFrame;
use tungstenite::{accept_hdr, Error as WsError, Message};

const ROOM_ALPHABET: &[u8] = b"ABCDEFGHJKLMNPQRSTUVWXYZ23456789";
const ICE_SERVERS_JSON: &str =
    r#"{"iceServers":[{"urls":"stun:stun.l.google.com:19302"},{"urls":"stun:stun.cloudflare.com:3478"}]}"#;

static ENTROPY_COUNTER: AtomicU64 = AtomicU64::new(1);

struct PendingOffer {
    peer: u8,
    session: String,
    offer_sdp: Option<String>,
    ice_candidates: Vec<String>,
    answer_applied: bool,
}

struct P2pRoom {
    code: String,
    host_token: String,
    metadata_json: String,
    created_at_ms: u64,
    // Lado Host
    host_tx: Option<Sender<Message>>,
    next_session_num: u64,
    pending_offers: HashMap<u8, PendingOffer>,
    // Lado Invitado (Joiner)
    join_peer: Option<u8>,
    join_session: Option<String>,
    join_offer_sdp: Option<String>,
    join_offer_ice: Vec<String>,
    join_tx: Option<Sender<Message>>,
    join_answer_sdp: Option<String>,
    join_answer_ice: Vec<String>,
}

#[derive(Default)]
pub struct P2pHub {
    rooms: Mutex<HashMap<String, P2pRoom>>,
}

impl P2pHub {
    pub fn new() -> Self {
        Self {
            rooms: Mutex::new(HashMap::new()),
        }
    }

    pub fn ice_servers_json(&self) -> &'static str {
        ICE_SERVERS_JSON
    }

    /// POST /bsz/rooms (llamado automaticamente por coop.js al crear sala como Host)
    pub fn create_room(&self, metadata_raw: &str) -> Result<String, String> {
        let trimmed = metadata_raw.trim();
        if !trimmed.starts_with('{') || !trimmed.ends_with('}') {
            return Err("Metadata de sala invalida".to_string());
        }

        let mut rooms = self.rooms.lock().unwrap();
        let mut code = generate_room_code();
        while rooms.contains_key(&code) {
            code = generate_room_code();
        }
        let host_token = generate_hex_token();
        let now_ms = epoch_ms();

        rooms.insert(
            code.clone(),
            P2pRoom {
                code: code.clone(),
                host_token: host_token.clone(),
                metadata_json: trimmed.to_string(),
                created_at_ms: now_ms,
                host_tx: None,
                next_session_num: 1,
                pending_offers: HashMap::new(),
                join_peer: None,
                join_session: None,
                join_offer_sdp: None,
                join_offer_ice: Vec::new(),
                join_tx: None,
                join_answer_sdp: None,
                join_answer_ice: Vec::new(),
            },
        );

        println!("[P2P] Sala creada por Host: {}", code);
        Ok(format!(
            r#"{{"code":"{}","hostToken":"{}"}}"#,
            code, host_token
        ))
    }

    /// GET /bsz/rooms/:code (llamado por coop.js al entrar como Invitado)
    pub fn get_room_metadata(&self, code: &str) -> Option<String> {
        let rooms = self.rooms.lock().unwrap();
        let room = rooms.get(code)?;
        let inner = room.metadata_json.trim();
        if inner.len() >= 2 && inner.starts_with('{') && inner.ends_with('}') {
            let body = inner[1..inner.len() - 1].trim();
            if body.is_empty() {
                Some(format!(r#"{{"createdAt":{}}}"#, room.created_at_ms))
            } else {
                Some(format!(r#"{{"createdAt":{},{}}}"#, room.created_at_ms, body))
            }
        } else {
            None
        }
    }

    /// POST /__local_api/p2p/create_offer (Host pide una nueva oferta P2P para peer 2..=4)
    pub fn host_start_offer(&self, body: &str) -> Result<String, String> {
        let code = extract_json_string_field(body, "code")
            .ok_or_else(|| "Falta el codigo de sala".to_string())?;
        let requested_peer = extract_json_u64_field(body, "peer").and_then(|v| {
            if (2..=4).contains(&v) {
                Some(v as u8)
            } else {
                None
            }
        });

        let mut rooms = self.rooms.lock().unwrap();
        let room = rooms
            .get_mut(&code)
            .ok_or_else(|| "Sala no encontrada".to_string())?;
        let host_tx = room
            .host_tx
            .as_ref()
            .ok_or_else(|| "El lobby del Host aun no esta conectado".to_string())?
            .clone();

        let peer = match requested_peer {
            Some(p) => p,
            None => {
                // Elegir el primer asiento libre (2..=4) que no tenga respuesta ya aplicada
                let mut chosen = None;
                for candidate in 2u8..=4u8 {
                    match room.pending_offers.get(&candidate) {
                        None => {
                            chosen = Some(candidate);
                            break;
                        }
                        Some(existing) if !existing.answer_applied => {
                            chosen = Some(candidate);
                            break;
                        }
                        _ => {}
                    }
                }
                chosen.ok_or_else(|| "La sala ya alcanzo el maximo de 4 jugadores".to_string())?
            }
        };

        let session = format!("s{}", room.next_session_num);
        room.next_session_num += 1;

        room.pending_offers.insert(
            peer,
            PendingOffer {
                peer,
                session: session.clone(),
                offer_sdp: None,
                ice_candidates: Vec::new(),
                answer_applied: false,
            },
        );

        let peer_msg = format!(
            r#"{{"type":"peer","peer":{},"session":"{}"}}"#,
            peer,
            escape_json_str(&session)
        );
        host_tx
            .send(Message::from(peer_msg))
            .map_err(|_| "No se pudo notificar al WebSocket del Host".to_string())?;

        println!(
            "[P2P] Host {} generando Oferta para Jugador {} (sesion {})",
            code, peer, session
        );

        Ok(format!(
            r#"{{"ok":true,"code":"{}","peer":{},"session":"{}"}}"#,
            escape_json_str(&code),
            peer,
            escape_json_str(&session)
        ))
    }

    /// GET /__local_api/p2p/offer?code=...&peer=...
    pub fn host_get_offer(&self, code: &str, peer: u8) -> Result<String, String> {
        let rooms = self.rooms.lock().unwrap();
        let room = rooms
            .get(code)
            .ok_or_else(|| "Sala no encontrada".to_string())?;
        let offer = room
            .pending_offers
            .get(&peer)
            .ok_or_else(|| "No hay oferta activa para ese jugador".to_string())?;

        let ready = offer.offer_sdp.is_some();
        let has_srflx = offer
            .ice_candidates
            .iter()
            .any(|c| c.contains("typ srflx"));
        let sdp_json = match &offer.offer_sdp {
            Some(s) => format!("\"{}\"", escape_json_str(s)),
            None => "null".to_string(),
        };

        Ok(format!(
            r#"{{"ok":true,"ready":{},"code":"{}","peer":{},"session":"{}","metadata":{},"sdp":{},"ice":[{}],"iceCount":{},"hasSrflx":{},"answerApplied":{}}}"#,
            ready,
            escape_json_str(&room.code),
            offer.peer,
            escape_json_str(&offer.session),
            room.metadata_json,
            sdp_json,
            offer.ice_candidates.join(","),
            offer.ice_candidates.len(),
            has_srflx,
            offer.answer_applied
        ))
    }

    /// POST /__local_api/p2p/apply_answer (Host pega la Respuesta del amigo)
    pub fn host_apply_answer(&self, body: &str) -> Result<String, String> {
        let code = extract_json_string_field(body, "code")
            .ok_or_else(|| "Falta el codigo de sala en la Respuesta".to_string())?;
        let peer_u64 = extract_json_u64_field(body, "peer")
            .ok_or_else(|| "Falta el numero de jugador en la Respuesta".to_string())?;
        if !(2..=4).contains(&peer_u64) {
            return Err("Numero de jugador invalido".to_string());
        }
        let peer = peer_u64 as u8;
        let session = extract_json_string_field(body, "session")
            .ok_or_else(|| "Falta la sesion en la Respuesta".to_string())?;
        let sdp = extract_json_string_field(body, "sdp")
            .ok_or_else(|| "Falta el SDP en la Respuesta".to_string())?;
        let ice_list = extract_json_raw_field(body, "ice")
            .map(|raw| extract_json_raw_array_items(&raw))
            .unwrap_or_default();

        let mut rooms = self.rooms.lock().unwrap();
        let room = rooms
            .get_mut(&code)
            .ok_or_else(|| "La sala no coincide con tu lobby actual".to_string())?;
        let host_tx = room
            .host_tx
            .as_ref()
            .ok_or_else(|| "El WebSocket del Host no esta activo".to_string())?
            .clone();

        if let Some(pending) = room.pending_offers.get_mut(&peer) {
            if pending.session != session {
                return Err("Esta Respuesta corresponde a una Oferta anterior. Pide una nueva Respuesta.".to_string());
            }
            pending.answer_applied = true;
        } else {
            return Err("No existe una Oferta pendiente para ese jugador".to_string());
        }

        let answer_msg = format!(
            r#"{{"type":"answer","peer":{},"session":"{}","sdp":"{}"}}"#,
            peer,
            escape_json_str(&session),
            escape_json_str(&sdp)
        );
        host_tx
            .send(Message::from(answer_msg))
            .map_err(|_| "Error enviando Respuesta al motor WebRTC".to_string())?;

        for cand in &ice_list {
            let ice_msg = format!(
                r#"{{"type":"ice","peer":{},"session":"{}","candidate":{}}}"#,
                peer,
                escape_json_str(&session),
                cand
            );
            let _ = host_tx.send(Message::from(ice_msg));
        }

        println!(
            "[P2P] Respuesta aplicada en Host {} para Jugador {} ({} candidatos ICE)",
            code,
            peer,
            ice_list.len()
        );

        Ok(format!(
            r#"{{"ok":true,"peer":{},"iceApplied":{}}}"#,
            peer,
            ice_list.len()
        ))
    }

    /// POST /__local_api/p2p/join_offer (Invitado pega la Oferta del Host antes de abrir el mapa)
    pub fn join_register_offer(&self, body: &str) -> Result<String, String> {
        let code = extract_json_string_field(body, "code")
            .ok_or_else(|| "Oferta invalida: falta code".to_string())?;
        if code.len() != 8 || !code.bytes().all(|b| b.is_ascii_uppercase() || (b'2'..=b'9').contains(&b)) {
            return Err("Codigo de sala invalido en la Oferta".to_string());
        }
        let peer_u64 = extract_json_u64_field(body, "peer")
            .ok_or_else(|| "Oferta invalida: falta peer".to_string())?;
        if !(2..=4).contains(&peer_u64) {
            return Err("Oferta invalida: peer fuera de rango".to_string());
        }
        let peer = peer_u64 as u8;
        let session = extract_json_string_field(body, "session")
            .ok_or_else(|| "Oferta invalida: falta session".to_string())?;
        let sdp = extract_json_string_field(body, "sdp")
            .ok_or_else(|| "Oferta invalida: falta sdp".to_string())?;
        let metadata_raw = extract_json_raw_field(body, "metadata")
            .ok_or_else(|| "Oferta invalida: falta metadata".to_string())?;
        if !metadata_raw.starts_with('{') || !metadata_raw.ends_with('}') {
            return Err("Oferta invalida: metadata corrupta".to_string());
        }
        let ice_list = extract_json_raw_field(body, "ice")
            .map(|raw| extract_json_raw_array_items(&raw))
            .unwrap_or_default();

        let mut rooms = self.rooms.lock().unwrap();
        rooms.insert(
            code.clone(),
            P2pRoom {
                code: code.clone(),
                host_token: String::new(),
                metadata_json: metadata_raw,
                created_at_ms: epoch_ms(),
                host_tx: None,
                next_session_num: 1,
                pending_offers: HashMap::new(),
                join_peer: Some(peer),
                join_session: Some(session),
                join_offer_sdp: Some(sdp),
                join_offer_ice: ice_list,
                join_tx: None,
                join_answer_sdp: None,
                join_answer_ice: Vec::new(),
            },
        );

        println!("[P2P] Oferta registrada como Invitado para sala {} (Jugador {})", code, peer);
        Ok(format!(
            r#"{{"ok":true,"code":"{}","peer":{}}}"#,
            escape_json_str(&code),
            peer
        ))
    }

    /// GET /__local_api/p2p/answer?code=... (Invitado lee su propia Respuesta generada por net.js)
    pub fn join_get_answer(&self, code: &str) -> Result<String, String> {
        let rooms = self.rooms.lock().unwrap();
        let room = rooms
            .get(code)
            .ok_or_else(|| "Sala no encontrada".to_string())?;
        let peer = room.join_peer.unwrap_or(2);
        let session = room.join_session.as_deref().unwrap_or("s1");
        let ready = room.join_answer_sdp.is_some();
        let has_srflx = room
            .join_answer_ice
            .iter()
            .any(|c| c.contains("typ srflx"));
        let sdp_json = match &room.join_answer_sdp {
            Some(s) => format!("\"{}\"", escape_json_str(s)),
            None => "null".to_string(),
        };

        Ok(format!(
            r#"{{"ok":true,"ready":{},"code":"{}","peer":{},"session":"{}","sdp":{},"ice":[{}],"iceCount":{},"hasSrflx":{}}}"#,
            ready,
            escape_json_str(&room.code),
            peer,
            escape_json_str(session),
            sdp_json,
            room.join_answer_ice.join(","),
            room.join_answer_ice.len(),
            has_srflx
        ))
    }

    /// POST /__local_api/p2p/join_connect (Invitado libera los candidatos ICE del Host cuando ya envio su Respuesta)
    pub fn join_flush_host_ice(&self, body: &str) -> Result<String, String> {
        let code = extract_json_string_field(body, "code")
            .ok_or_else(|| "Falta el codigo de sala".to_string())?;
        let rooms = self.rooms.lock().unwrap();
        let room = rooms
            .get(&code)
            .ok_or_else(|| "Sala no encontrada".to_string())?;
        let join_tx = room
            .join_tx
            .as_ref()
            .ok_or_else(|| "El WebSocket del Invitado no esta activo".to_string())?
            .clone();
        let session = room
            .join_session
            .clone()
            .unwrap_or_else(|| "s1".to_string());

        let mut sent = 0usize;
        for cand in &room.join_offer_ice {
            let ice_msg = format!(
                r#"{{"type":"ice","peer":1,"session":"{}","candidate":{}}}"#,
                escape_json_str(&session),
                cand
            );
            if join_tx.send(Message::from(ice_msg)).is_ok() {
                sent += 1;
            }
        }
        println!("[P2P] Invitado {} libero {} candidatos ICE del Host", code, sent);
        Ok(format!(r#"{{"ok":true,"iceSent":{}}}"#, sent))
    }

    fn on_host_message(&self, code: &str, payload: &str) {
        let Some(msg_type) = extract_json_string_field(payload, "type") else {
            return;
        };
        let Some(peer_u64) = extract_json_u64_field(payload, "peer") else {
            return;
        };
        let peer = peer_u64 as u8;
        let session = extract_json_string_field(payload, "session").unwrap_or_default();

        let mut rooms = self.rooms.lock().unwrap();
        let Some(room) = rooms.get_mut(code) else {
            return;
        };
        let Some(pending) = room.pending_offers.get_mut(&peer) else {
            return;
        };
        if !session.is_empty() && pending.session != session {
            return;
        }

        if msg_type == "offer" {
            if let Some(sdp) = extract_json_string_field(payload, "sdp") {
                pending.offer_sdp = Some(sdp);
            }
        } else if msg_type == "ice" {
            if let Some(cand) = extract_json_raw_field(payload, "candidate") {
                if pending.ice_candidates.len() < 64 {
                    pending.ice_candidates.push(cand);
                }
            }
        }
    }

    fn on_join_message(&self, code: &str, payload: &str) {
        let Some(msg_type) = extract_json_string_field(payload, "type") else {
            return;
        };
        let mut rooms = self.rooms.lock().unwrap();
        let Some(room) = rooms.get_mut(code) else {
            return;
        };

        if msg_type == "answer" {
            if let Some(sdp) = extract_json_string_field(payload, "sdp") {
                room.join_answer_sdp = Some(sdp);
            }
        } else if msg_type == "ice" {
            if let Some(cand) = extract_json_raw_field(payload, "candidate") {
                if room.join_answer_ice.len() < 64 {
                    room.join_answer_ice.push(cand);
                }
            }
        }
    }
}

/// WebSocket local para /bsz/rooms/:code/socket?role=host|join&token=...
pub fn handle_p2p_ws(stream: TcpStream, hub: Arc<P2pHub>) {
    let _ = stream.set_nodelay(true);
    let mut captured_uri = String::new();

    let ws_res = accept_hdr(stream, |req: &Request, resp: Response| -> Result<Response, ErrorResponse> {
        captured_uri = req.uri().to_string();
        Ok(resp)
    });

    let mut ws = match ws_res {
        Ok(w) => w,
        Err(e) => {
            eprintln!("[P2P WS] Error en handshake: {}", e);
            return;
        }
    };

    let Some((code, role, token)) = parse_p2p_socket_uri(&captured_uri) else {
        let _ = ws.close(Some(CloseFrame {
            code: CloseCode::from(4003),
            reason: "Invalid room socket URI".into(),
        }));
        let _ = ws.flush();
        return;
    };

    let (tx, rx): (Sender<Message>, Receiver<Message>) = mpsc::channel();
    let is_host = role == "host";

    let init_ok = {
        let mut rooms = hub.rooms.lock().unwrap();
        if let Some(room) = rooms.get_mut(&code) {
            if is_host {
                if !room.host_token.is_empty() && token != room.host_token {
                    false
                } else {
                    room.host_tx = Some(tx.clone());
                    let welcome = format!(
                        r#"{{"type":"welcome","peer":1,"metadata":{}}}"#,
                        room.metadata_json
                    );
                    let _ = tx.send(Message::from(welcome));
                    println!("[P2P WS] Host conectado a sala {}", code);
                    true
                }
            } else if role == "join" {
                let peer = room.join_peer.unwrap_or(2);
                let session = room
                    .join_session
                    .clone()
                    .unwrap_or_else(|| "s1".to_string());
                room.join_tx = Some(tx.clone());
                room.join_answer_sdp = None;
                room.join_answer_ice.clear();

                let welcome = format!(
                    r#"{{"type":"welcome","peer":{},"metadata":{}}}"#,
                    peer, room.metadata_json
                );
                let _ = tx.send(Message::from(welcome));

                if let Some(ref offer_sdp) = room.join_offer_sdp {
                    let peer_msg = format!(
                        r#"{{"type":"peer","peer":1,"session":"{}"}}"#,
                        escape_json_str(&session)
                    );
                    let offer_msg = format!(
                        r#"{{"type":"offer","peer":1,"session":"{}","sdp":"{}"}}"#,
                        escape_json_str(&session),
                        escape_json_str(offer_sdp)
                    );
                    let _ = tx.send(Message::from(peer_msg));
                    let _ = tx.send(Message::from(offer_msg));
                    // No enviamos join_offer_ice todavia para que WebRTC genere la Respuesta
                    // sin iniciar el chequeo ICE antes de que el Host reciba dicha Respuesta.
                }
                println!("[P2P WS] Invitado (Jugador {}) conectado a sala {}", peer, code);
                true
            } else {
                false
            }
        } else {
            false
        }
    };

    if !init_ok {
        let _ = ws.close(Some(CloseFrame {
            code: CloseCode::from(4004),
            reason: "Room not found".into(),
        }));
        let _ = ws.flush();
        return;
    }

    let _ = ws.get_ref().set_read_timeout(Some(Duration::from_millis(5)));

    loop {
        let mut closed = false;
        while let Ok(out_msg) = rx.try_recv() {
            if matches!(out_msg, Message::Close(_)) {
                let _ = ws.send(out_msg);
                closed = true;
                break;
            }
            if ws.send(out_msg).is_err() {
                closed = true;
                break;
            }
        }
        if closed {
            break;
        }

        match ws.read() {
            Ok(Message::Text(txt)) => {
                let s: &str = txt.as_ref();
                if is_host {
                    hub.on_host_message(&code, s);
                } else {
                    hub.on_join_message(&code, s);
                }
            }
            Ok(Message::Ping(p)) => {
                let _ = ws.send(Message::Pong(p));
            }
            Ok(Message::Close(_)) => break,
            Ok(_) => {}
            Err(WsError::Io(ref io_err))
                if io_err.kind() == ErrorKind::WouldBlock || io_err.kind() == ErrorKind::TimedOut =>
            {
                // Timeout corto para drenar mensajes salientes sin bloquear
            }
            Err(_) => break,
        }
    }

    let mut rooms = hub.rooms.lock().unwrap();
    if let Some(room) = rooms.get_mut(&code) {
        if is_host {
            room.host_tx = None;
        } else {
            room.join_tx = None;
        }
    }
}

fn parse_p2p_socket_uri(uri: &str) -> Option<(String, String, String)> {
    let (path, query) = match uri.split_once('?') {
        Some((p, q)) => (p, q),
        None => (uri, ""),
    };
    let rest = path.strip_prefix("/bsz/rooms/")?;
    let code = rest.strip_suffix("/socket")?;
    if code.is_empty() || code.contains('/') {
        return None;
    }

    let mut role = String::new();
    let mut token = String::new();
    for pair in query.split('&') {
        if let Some((k, v)) = pair.split_once('=') {
            match k {
                "role" => role = v.to_string(),
                "token" => token = v.to_string(),
                _ => {}
            }
        }
    }
    if role != "host" && role != "join" {
        return None;
    }
    Some((code.to_string(), role, token))
}

fn epoch_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn next_rand_u64() -> u64 {
    let t = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0x9e37_79b9_7f4a_7c15);
    let c = ENTROPY_COUNTER.fetch_add(1, Ordering::Relaxed);
    let mut x = t ^ c.wrapping_mul(0x9e37_79b9_7f4a_7c15);
    x ^= x >> 30;
    x = x.wrapping_mul(0xbf58_476d_1ce4_e5b9);
    x ^= x >> 27;
    x = x.wrapping_mul(0x94d0_49bb_1331_11eb);
    x ^ (x >> 31)
}

fn generate_room_code() -> String {
    let mut out = String::with_capacity(8);
    let mut bits = next_rand_u64();
    for _ in 0..8 {
        let idx = (bits as usize) % ROOM_ALPHABET.len();
        out.push(ROOM_ALPHABET[idx] as char);
        bits = (bits >> 5) ^ next_rand_u64();
    }
    out
}

fn generate_hex_token() -> String {
    format!("{:016x}{:016x}", next_rand_u64(), next_rand_u64())
}

pub fn escape_json_str(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out
}

// =============================================================================
// Extractor JSON ligero que preserva sub-objetos y arreglos sin alterar tipos
// =============================================================================

fn skip_ws(b: &[u8], mut i: usize) -> usize {
    while i < b.len() && matches!(b[i], b' ' | b'\t' | b'\r' | b'\n') {
        i += 1;
    }
    i
}

fn skip_json_string(b: &[u8], start: usize) -> Option<usize> {
    if b.get(start) != Some(&b'"') {
        return None;
    }
    let mut i = start + 1;
    while i < b.len() {
        match b[i] {
            b'\\' => i += 2,
            b'"' => return Some(i + 1),
            _ => i += 1,
        }
    }
    None
}

fn skip_json_value(b: &[u8], start: usize) -> Option<usize> {
    let i = skip_ws(b, start);
    let ch = *b.get(i)?;
    match ch {
        b'"' => skip_json_string(b, i),
        b'{' | b'[' => {
            let mut depth = 0usize;
            let mut pos = i;
            while pos < b.len() {
                match b[pos] {
                    b'"' => pos = skip_json_string(b, pos)?,
                    b'{' | b'[' => {
                        depth += 1;
                        pos += 1;
                    }
                    b'}' | b']' => {
                        depth -= 1;
                        pos += 1;
                        if depth == 0 {
                            return Some(pos);
                        }
                    }
                    _ => pos += 1,
                }
            }
            None
        }
        _ => {
            let mut pos = i;
            while pos < b.len()
                && !matches!(b[pos], b',' | b'}' | b']' | b' ' | b'\t' | b'\r' | b'\n')
            {
                pos += 1;
            }
            Some(pos)
        }
    }
}

fn unescape_json_string(raw: &str) -> Option<String> {
    if raw.len() < 2 || !raw.starts_with('"') || !raw.ends_with('"') {
        return None;
    }
    let inner = &raw[1..raw.len() - 1];
    let mut out = String::with_capacity(inner.len());
    let mut chars = inner.chars();
    while let Some(c) = chars.next() {
        if c == '\\' {
            match chars.next()? {
                '"' => out.push('"'),
                '\\' => out.push('\\'),
                '/' => out.push('/'),
                'b' => out.push('\u{0008}'),
                'f' => out.push('\u{000c}'),
                'n' => out.push('\n'),
                'r' => out.push('\r'),
                't' => out.push('\t'),
                'u' => {
                    let mut hex = String::with_capacity(4);
                    for _ in 0..4 {
                        hex.push(chars.next()?);
                    }
                    if let Ok(code) = u32::from_str_radix(&hex, 16) {
                        if let Some(ch) = char::from_u32(code) {
                            out.push(ch);
                        }
                    }
                }
                other => out.push(other),
            }
        } else {
            out.push(c);
        }
    }
    Some(out)
}

fn extract_json_raw_field(json: &str, target_key: &str) -> Option<String> {
    let b = json.as_bytes();
    let mut i = skip_ws(b, 0);
    if b.get(i) != Some(&b'{') {
        return None;
    }
    i += 1;
    loop {
        i = skip_ws(b, i);
        if b.get(i) == Some(&b'}') || i >= b.len() {
            return None;
        }
        let key_end = skip_json_string(b, i)?;
        let key_raw = std::str::from_utf8(&b[i..key_end]).ok()?;
        let key = unescape_json_string(key_raw)?;
        i = skip_ws(b, key_end);
        if b.get(i) != Some(&b':') {
            return None;
        }
        i = skip_ws(b, i + 1);
        let val_start = i;
        let val_end = skip_json_value(b, val_start)?;
        if key == target_key {
            return std::str::from_utf8(&b[val_start..val_end])
                .ok()
                .map(|s| s.trim().to_string());
        }
        i = skip_ws(b, val_end);
        if b.get(i) == Some(&b',') {
            i += 1;
        } else {
            return None;
        }
    }
}

fn extract_json_string_field(json: &str, target_key: &str) -> Option<String> {
    let raw = extract_json_raw_field(json, target_key)?;
    unescape_json_string(&raw)
}

fn extract_json_u64_field(json: &str, target_key: &str) -> Option<u64> {
    let raw = extract_json_raw_field(json, target_key)?;
    raw.parse::<u64>().ok()
}

fn extract_json_raw_array_items(raw_array: &str) -> Vec<String> {
    let b = raw_array.as_bytes();
    let mut i = skip_ws(b, 0);
    if b.get(i) != Some(&b'[') {
        return Vec::new();
    }
    i += 1;
    let mut items = Vec::new();
    loop {
        i = skip_ws(b, i);
        if i >= b.len() || b[i] == b']' {
            break;
        }
        let start = i;
        let Some(end) = skip_json_value(b, start) else {
            break;
        };
        if let Ok(s) = std::str::from_utf8(&b[start..end]) {
            let trimmed = s.trim();
            if !trimmed.is_empty() {
                items.push(trimmed.to_string());
            }
        }
        i = skip_ws(b, end);
        if b.get(i) == Some(&b',') {
            i += 1;
        } else {
            break;
        }
    }
    items
}
