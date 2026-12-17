// BO1 Zombies Local Launcher (bo1.exe - Rust + WebView2 + Co-op LAN & Relay)
// -----------------------------------------------------------------------------
// Ejecuta el juego 100% en local desde ./data/ (con respaldo automatico a ./backup/):
//   1. Servidor HTTP/1.1 local en 127.0.0.1:18765 con COOP/COEP/CORP + Range 206.
//   2. Relay Co-op LAN WebSocket integrado en 0.0.0.0:18766 (sin nube ni limites)
//      + puente TLS/WebSocket para Cloudflare Workers (sin errores CORS).
//   3. Boton "LAN / Co-op" integrado en la pantalla de inicio para crear/unirse a
//      salas LAN (Wi-Fi, cable, Tailscale, ZeroTier) o usar un Relay en linea.
//   4. Ventana nativa WebView2 con perfil persistente en data/webview_profile/.
//
// Compilacion:
//   cd bo1
//   cargo build --release
//   (el ejecutable queda en target\release\bo1.exe; copialo junto a data\)

mod downloader;
mod p2p;
mod relay;

use std::env;
use std::fs::{self, File};
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::thread;

use tao::dpi::LogicalSize;
use tao::event::{Event, WindowEvent};
use tao::event_loop::{ControlFlow, EventLoopBuilder, EventLoopProxy};
use tao::window::{Fullscreen, WindowBuilder};
use wry::{WebContext, WebViewBuilder};

use crate::downloader::DynamicDownloader;
use crate::p2p::{handle_p2p_ws, P2pHub};
use crate::relay::{detect_local_ips, handle_ws_connection, RelayHub, PROTOCOL_VERSION};

const DEFAULT_PORT: u16 = 18765;
const DEFAULT_LAN_PORT: u16 = 18766;
const UI_SCRIPT_JS: &str = include_str!("ui_script.js");

struct LauncherConfig {
    data_dir: PathBuf,
    used_legacy_backup_name: bool,
    coop_js_path: Option<PathBuf>,
    port: u16,
    lan_port: u16,
    enable_lan: bool,
    initial_relay: Option<String>,
    initial_map: Option<String>,
    inject_coop: bool,
    devtools: bool,
    auto_download: bool,
}

#[derive(Debug, Clone, Copy)]
enum UserEvent {
    ToggleFullscreen,
    SetFullscreen(bool),
}

struct ServerState {
    data_dir: PathBuf,
    web_root: PathBuf, // data/vel.gg/bsz
    coop_js_path: Option<PathBuf>,
    inject_coop: bool,
    port: u16,
    lan_port: u16,
    hub: Arc<RelayHub>,
    p2p: Arc<P2pHub>,
    downloader: Arc<DynamicDownloader>,
    event_proxy: EventLoopProxy<UserEvent>,
    remote_relay: Mutex<Option<String>>,
}

fn main() {
    let config = match parse_args() {
        Ok(Some(c)) => c,
        Ok(None) => return,
        Err(e) => {
            eprintln!("Error: {}", e);
            std::process::exit(1);
        }
    };

    let web_root = config.data_dir.join("vel.gg").join("bsz");
    if !web_root.exists() {
        if config.auto_download {
            if let Err(e) = fs::create_dir_all(&web_root) {
                eprintln!("No se pudo crear '{}': {}", web_root.display(), e);
                std::process::exit(1);
            }
            let _ = fs::create_dir_all(config.data_dir.join("game"));
            let _ = fs::create_dir_all(config.data_dir.join("maps"));
        } else {
            eprintln!(
                "No se encontro la carpeta del juego en '{}'.",
                web_root.display()
            );
            eprintln!("Quita --offline para descargar los archivos automaticamente o pasa --data <ruta>.");
            std::process::exit(1);
        }
    }

    let listener = TcpListener::bind(("127.0.0.1", config.port))
        .or_else(|_| TcpListener::bind(("127.0.0.1", 0)))
        .expect("No se pudo abrir el servidor HTTP local en 127.0.0.1");
    let actual_port = listener.local_addr().unwrap().port();

    let lan_listener = if config.enable_lan {
        TcpListener::bind(("0.0.0.0", config.lan_port))
            .or_else(|_| TcpListener::bind(("0.0.0.0", 0)))
            .ok()
    } else {
        None
    };
    let actual_lan_port = lan_listener
        .as_ref()
        .and_then(|l| l.local_addr().ok())
        .map(|a| a.port())
        .unwrap_or(config.lan_port);

    let event_loop = EventLoopBuilder::<UserEvent>::with_user_event().build();
    let event_proxy = event_loop.create_proxy();

    let hub = Arc::new(RelayHub::new());
    let p2p = Arc::new(P2pHub::new());
    let downloader = Arc::new(DynamicDownloader::new(config.auto_download));
    let state = Arc::new(ServerState {
        data_dir: config.data_dir.clone(),
        web_root,
        coop_js_path: config.coop_js_path.clone(),
        inject_coop: config.inject_coop,
        port: actual_port,
        lan_port: actual_lan_port,
        hub: Arc::clone(&hub),
        p2p: Arc::clone(&p2p),
        downloader: Arc::clone(&downloader),
        event_proxy,
        remote_relay: Mutex::new(config.initial_relay.clone()),
    });

    let ips = detect_local_ips();
    println!("================================================================");
    println!("  BO1 Zombies Local (bo1.exe - Single Player & Multijugador P2P)");
    println!("================================================================");
    println!("Datos    : {}", state.data_dir.display());
    if config.used_legacy_backup_name {
        println!("Aviso    : usando 'backup/' por compatibilidad (puedes renombrarla a 'data/')");
    }
    println!("Servidor : http://127.0.0.1:{}/bsz/", actual_port);
    println!("Co-op P2P: WebRTC directo sin servidor (Single Player / Multijugador)");
    if state.downloader.is_enabled() {
        println!("Descarga : dinamica bajo demanda (cache local automatico en data/)");
    } else {
        println!("Descarga : desactivada (--offline)");
    }
    if lan_listener.is_some() {
        let ip_label = ips.first().map(|s| s.as_str()).unwrap_or("127.0.0.1");
        println!("LAN Coop : activo en {}:{}", ip_label, actual_lan_port);
    }
    if state.inject_coop && state.coop_js_path.is_some() {
        println!("Co-op JS : activo (LAN + Relay Online + Modo Diversion + Control)");
    }

    // 1. Hilo del servidor HTTP + puente WebSocket local (127.0.0.1)
    let server_state = Arc::clone(&state);
    thread::spawn(move || {
        for incoming in listener.incoming() {
            if let Ok(stream) = incoming {
                let st = Arc::clone(&server_state);
                thread::spawn(move || handle_client(stream, &st, false));
            }
        }
    });

    // 2. Hilo del servidor Relay LAN (0.0.0.0:18766) para invitados en la red
    if let Some(lan_sock) = lan_listener {
        let lan_state = Arc::clone(&state);
        thread::spawn(move || {
            for incoming in lan_sock.incoming() {
                if let Ok(stream) = incoming {
                    let st = Arc::clone(&lan_state);
                    thread::spawn(move || handle_client(stream, &st, true));
                }
            }
        });
    }

    let start_url = match config.initial_map {
        Some(ref slug) => format!("http://127.0.0.1:{}/bsz/{}?mode=single", actual_port, slug),
        None => format!("http://127.0.0.1:{}/bsz/", actual_port),
    };

    let profile_dir = config.data_dir.join("webview_profile");
    let _ = fs::create_dir_all(&profile_dir);

    let window = WindowBuilder::new()
        .with_title("BO1 Zombies")
        .with_inner_size(LogicalSize::new(1280.0, 720.0))
        .build(&event_loop)
        .expect("No se pudo crear la ventana nativa");

    let mut web_context = WebContext::new(Some(profile_dir));
    let _webview = WebViewBuilder::new_with_web_context(&mut web_context)
        .with_url(&start_url)
        .with_autoplay(true)
        .with_devtools(config.devtools)
        .build(&window)
        .expect("No se pudo inicializar WebView2 (verifica que WebView2 Runtime este instalado)");

    event_loop.run(move |event, _, control_flow| {
        *control_flow = ControlFlow::Wait;
        match event {
            Event::WindowEvent {
                event: WindowEvent::CloseRequested,
                ..
            } => {
                *control_flow = ControlFlow::Exit;
            }
            Event::UserEvent(user_ev) => match user_ev {
                UserEvent::ToggleFullscreen => {
                    if window.fullscreen().is_some() {
                        window.set_fullscreen(None);
                    } else {
                        window.set_fullscreen(Some(Fullscreen::Borderless(None)));
                    }
                }
                UserEvent::SetFullscreen(enable) => {
                    if enable {
                        window.set_fullscreen(Some(Fullscreen::Borderless(None)));
                    } else {
                        window.set_fullscreen(None);
                    }
                }
            },
            _ => {}
        }
    });
}

// =============================================================================
// Argumentos CLI y autodeteccion de ./data/ (con respaldo ./backup/) y coop.js
// =============================================================================

fn parse_args() -> Result<Option<LauncherConfig>, String> {
    let mut data_override: Option<PathBuf> = None;
    let mut port: u16 = DEFAULT_PORT;
    let mut lan_port: u16 = DEFAULT_LAN_PORT;
    let mut enable_lan = false;
    let mut initial_relay: Option<String> = None;
    let mut initial_map: Option<String> = None;
    let mut inject_coop = false;
    let mut devtools = true;
    let mut auto_download = true;

    let args: Vec<String> = env::args().skip(1).collect();
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--help" | "-h" => {
                println!("BO1 Zombies Local Launcher (bo1.exe)");
                println!();
                println!("Opciones:");
                println!("  --data <ruta>      Ruta a la carpeta data/ (autodetectada si se omite)");
                println!("  --port <N>         Puerto HTTP local (por defecto: {})", DEFAULT_PORT);
                println!("  --lan-port <N>     Puerto del relay LAN (por defecto: {})", DEFAULT_LAN_PORT);
                println!("  --no-lan           Desactiva la escucha LAN en 0.0.0.0");
                println!("  --relay <url>      Relay remoto inicial (ej: ws://192.168.1.50:18766)");
                println!("  --map <slug>       Abre directo un mapa (ej: kino, five, moon, riese)");
                println!("  --no-coop          No inyecta extension/coop.js");
                println!("  --offline          Desactiva la descarga dinamica de archivos faltantes");
                println!("  --no-devtools      Desactiva DevTools (F12)");
                println!("  --help, -h         Muestra esta ayuda");
                return Ok(None);
            }
            "--data" | "--backup" => {
                if i + 1 >= args.len() {
                    return Err(format!("Falta valor para {}", args[i]));
                }
                data_override = Some(PathBuf::from(&args[i + 1]));
                i += 2;
            }
            "--port" => {
                if i + 1 >= args.len() {
                    return Err("Falta valor para --port".to_string());
                }
                port = args[i + 1]
                    .parse::<u16>()
                    .map_err(|_| format!("Puerto invalido: {}", args[i + 1]))?;
                i += 2;
            }
            "--lan-port" => {
                if i + 1 >= args.len() {
                    return Err("Falta valor para --lan-port".to_string());
                }
                lan_port = args[i + 1]
                    .parse::<u16>()
                    .map_err(|_| format!("Puerto LAN invalido: {}", args[i + 1]))?;
                i += 2;
            }
            "--no-lan" => {
                enable_lan = false;
                i += 1;
            }
            "--relay" => {
                if i + 1 >= args.len() {
                    return Err("Falta valor para --relay".to_string());
                }
                initial_relay = Some(args[i + 1].clone());
                i += 2;
            }
            "--map" => {
                if i + 1 >= args.len() {
                    return Err("Falta valor para --map".to_string());
                }
                initial_map = Some(args[i + 1].clone());
                i += 2;
            }
            "--no-coop" => {
                inject_coop = false;
                i += 1;
            }
            "--offline" => {
                auto_download = false;
                i += 1;
            }
            "--no-devtools" => {
                devtools = false;
                i += 1;
            }
            other => return Err(format!("Argumento desconocido: {}", other)),
        }
    }

    let (data_dir, used_legacy_backup_name) = match data_override {
        Some(p) => (p, false),
        None => find_data_dir().unwrap_or_else(|| (PathBuf::from("data"), false)),
    };

    let coop_js_path = find_coop_js(&data_dir);

    Ok(Some(LauncherConfig {
        data_dir,
        used_legacy_backup_name,
        coop_js_path,
        port,
        lan_port,
        enable_lan,
        initial_relay,
        initial_map,
        inject_coop,
        devtools,
        auto_download,
    }))
}

fn find_data_dir() -> Option<(PathBuf, bool)> {
    let mut roots = Vec::new();
    if let Ok(cwd) = env::current_dir() {
        roots.push(cwd);
    }
    if let Ok(exe) = env::current_exe() {
        if let Some(dir) = exe.parent() {
            roots.push(dir.to_path_buf());
        }
    }

    // 1. Buscar primero "data/"
    for start in &roots {
        let mut cur = Some(start.as_path());
        for _ in 0..5 {
            if let Some(dir) = cur {
                let candidate = dir.join("data");
                if candidate.join("vel.gg").join("bsz").exists() {
                    return Some((candidate, false));
                }
                cur = dir.parent();
            } else {
                break;
            }
        }
    }

    // 2. Respaldo automatico a "backup/" si aun no se ha renombrado
    for start in &roots {
        let mut cur = Some(start.as_path());
        for _ in 0..5 {
            if let Some(dir) = cur {
                let candidate = dir.join("backup");
                if candidate.join("vel.gg").join("bsz").exists() {
                    return Some((candidate, true));
                }
                cur = dir.parent();
            } else {
                break;
            }
        }
    }

    None
}

fn find_coop_js(data_dir: &Path) -> Option<PathBuf> {
    if let Some(project_root) = data_dir.parent() {
        let p = project_root.join("extension").join("coop.js");
        if p.exists() {
            return Some(p);
        }
    }
    let fallback = PathBuf::from("extension").join("coop.js");
    if fallback.exists() {
        return Some(fallback);
    }
    None
}

// =============================================================================
// Servidor HTTP/1.1 + despacho WebSocket mediante peek()
// =============================================================================

fn peek_ws_upgrade_path(stream: &TcpStream) -> Option<String> {
    let mut buf = [0u8; 2048];
    let n = match stream.peek(&mut buf) {
        Ok(n) if n > 0 => n,
        _ => return None,
    };
    let head = String::from_utf8_lossy(&buf[..n]);
    let lower = head.to_ascii_lowercase();
    if !(lower.contains("upgrade: websocket") || lower.starts_with("get /v1/rooms/")) {
        return None;
    }
    let first_line = head.lines().next().unwrap_or("");
    let raw_target = first_line.split_whitespace().nth(1).unwrap_or("/");
    let path = raw_target.split('?').next().unwrap_or("/");
    Some(path.to_string())
}

fn read_http_body<R: Read>(reader: &mut R, content_length: usize, max_bytes: usize) -> String {
    let to_read = content_length.min(max_bytes);
    let mut buf = vec![0u8; to_read];
    if to_read > 0 {
        let _ = reader.read_exact(&mut buf);
    }
    String::from_utf8_lossy(&buf).into_owned()
}

fn query_param(raw_target: &str, key: &str) -> Option<String> {
    let query = raw_target.split_once('?')?.1;
    for pair in query.split('&') {
        if let Some((k, v)) = pair.split_once('=') {
            if k == key {
                return Some(percent_decode(v));
            }
        }
    }
    None
}

fn handle_client(mut stream: TcpStream, state: &ServerState, is_lan_listener: bool) {
    // Despachar conexiones WebSocket sin consumir el stream HTTP
    if let Some(ws_path) = peek_ws_upgrade_path(&stream) {
        if !is_lan_listener && ws_path.starts_with("/bsz/rooms/") {
            handle_p2p_ws(stream, Arc::clone(&state.p2p));
            return;
        }
        let target = if is_lan_listener {
            None
        } else {
            state.remote_relay.lock().unwrap().clone()
        };
        handle_ws_connection(stream, Arc::clone(&state.hub), target);
        return;
    }

    let mut reader = BufReader::new(match stream.try_clone() {
        Ok(s) => s,
        Err(_) => return,
    });

    let mut request_line = String::new();
    if reader.read_line(&mut request_line).unwrap_or(0) == 0 {
        return;
    }

    let parts: Vec<&str> = request_line.split_whitespace().collect();
    if parts.len() < 2 {
        return;
    }
    let method = parts[0];
    let raw_target = parts[1];

    let mut range_header: Option<String> = None;
    let mut content_length: usize = 0;
    loop {
        let mut line = String::new();
        match reader.read_line(&mut line) {
            Ok(0) | Err(_) => break,
            Ok(_) => {
                let trimmed = line.trim();
                if trimmed.is_empty() {
                    break;
                }
                if let Some((k, v)) = trimmed.split_once(':') {
                    if k.eq_ignore_ascii_case("range") {
                        range_header = Some(v.trim().to_string());
                    } else if k.eq_ignore_ascii_case("content-length") {
                        content_length = v.trim().parse::<usize>().unwrap_or(0);
                    }
                }
            }
        }
    }

    if method == "OPTIONS" {
        let resp = "HTTP/1.1 204 No Content\r\n\
            Access-Control-Allow-Origin: *\r\n\
            Access-Control-Allow-Methods: GET, HEAD, POST, OPTIONS\r\n\
            Access-Control-Allow-Headers: *\r\n\
            Cross-Origin-Opener-Policy: same-origin\r\n\
            Cross-Origin-Embedder-Policy: require-corp\r\n\
            Cross-Origin-Resource-Policy: same-origin\r\n\
            Connection: close\r\n\r\n";
        let _ = stream.write_all(resp.as_bytes());
        return;
    }

    let path_preview = raw_target.split('?').next().unwrap_or("/");
    let head_only = method == "HEAD";

    // Endpoints ligeros del relay (/health y /usage) en ambos puertos
    if path_preview == "/health" {
        let body = format!(r#"{{"ok":true,"protocol":{}}}"#, PROTOCOL_VERSION);
        send_bytes(&mut stream, 200, "OK", "application/json; charset=utf-8", body.as_bytes(), head_only);
        return;
    }
    if path_preview == "/usage" {
        send_bytes(&mut stream, 200, "OK", "application/json; charset=utf-8", b"{}", head_only);
        return;
    }

    // En el puerto LAN (0.0.0.0:18766) solo exponemos el relay, nunca archivos locales
    if is_lan_listener {
        send_bytes(&mut stream, 404, "Not Found", "application/json; charset=utf-8", br#"{"error":"not_found"}"#, head_only);
        return;
    }

    // API interna del launcher para la interfaz LAN / Relay Online
    if path_preview == "/__local_api/info" && (method == "GET" || method == "HEAD") {
        let ips = detect_local_ips();
        let ips_json: Vec<String> = ips.iter().map(|ip| format!("\"{}\"", ip)).collect();
        let target = state.remote_relay.lock().unwrap().clone().unwrap_or_default();
        let mode = if target.is_empty() { "local" } else { "remote" };
        let body = format!(
            r#"{{"localIps":[{}],"lanPort":{},"httpPort":{},"relayMode":"{}","remoteTarget":"{}"}}"#,
            ips_json.join(","),
            state.lan_port,
            state.port,
            mode,
            escape_json_str(&target)
        );
        send_bytes(&mut stream, 200, "OK", "application/json; charset=utf-8", body.as_bytes(), head_only);
        return;
    }

    if path_preview == "/__local_api/relay" && method == "POST" {
        let to_read = content_length.min(4096);
        let mut body_buf = vec![0u8; to_read];
        if to_read > 0 {
            let _ = reader.read_exact(&mut body_buf);
        }
        let body_str = String::from_utf8_lossy(&body_buf);
        let new_target = parse_json(&body_str)
            .ok()
            .and_then(|v| v.get_str("target").map(|s| s.trim().to_string()))
            .unwrap_or_default();

        {
            let mut guard = state.remote_relay.lock().unwrap();
            if new_target.is_empty() {
                *guard = None;
                println!("[CO-OP] Modo Relay LAN local activado");
            } else {
                println!("[CO-OP] Puente WebSocket apuntando a: {}", new_target);
                *guard = Some(new_target.clone());
            }
        }

        let resp = format!(r#"{{"ok":true,"target":"{}"}}"#, escape_json_str(&new_target));
        send_bytes(&mut stream, 200, "OK", "application/json; charset=utf-8", resp.as_bytes(), false);
        return;
    }

    if path_preview == "/bsz/telemetry" {
        let resp = "HTTP/1.1 204 No Content\r\n\
            Access-Control-Allow-Origin: *\r\n\
            Cross-Origin-Opener-Policy: same-origin\r\n\
            Cross-Origin-Embedder-Policy: require-corp\r\n\
            Cross-Origin-Resource-Policy: same-origin\r\n\
            Connection: close\r\n\r\n";
        let _ = stream.write_all(resp.as_bytes());
        return;
    }

    // Control nativo de Windowed Fullscreen (Borderless) desde Alt+Enter / F11 / checkbox Fullscreen
    if path_preview == "/__local_api/fullscreen" && method == "POST" {
        let body = read_http_body(&mut reader, content_length, 1024);
        let mode = parse_json(&body)
            .ok()
            .and_then(|v| v.get_str("mode").map(|s| s.to_ascii_lowercase()))
            .unwrap_or_else(|| "toggle".to_string());
        let ev = match mode.as_str() {
            "on" | "true" | "enter" => UserEvent::SetFullscreen(true),
            "off" | "false" | "exit" => UserEvent::SetFullscreen(false),
            _ => UserEvent::ToggleFullscreen,
        };
        let _ = state.event_proxy.send_event(ev);
        send_bytes(&mut stream, 200, "OK", "application/json; charset=utf-8", br#"{"ok":true}"#, false);
        return;
    }

    // API interna P2P WebRTC directo (sin servidor ni relay)
    if path_preview == "/__local_api/p2p/create_offer" && method == "POST" {
        let body = read_http_body(&mut reader, content_length, 64 * 1024);
        match state.p2p.host_start_offer(&body) {
            Ok(json) => send_bytes(&mut stream, 200, "OK", "application/json; charset=utf-8", json.as_bytes(), false),
            Err(err) => {
                let msg = format!(r#"{{"error":"{}"}}"#, escape_json_str(&err));
                send_bytes(&mut stream, 400, "Bad Request", "application/json; charset=utf-8", msg.as_bytes(), false);
            }
        }
        return;
    }

    if path_preview == "/__local_api/p2p/offer" && (method == "GET" || method == "HEAD") {
        let code = query_param(raw_target, "code").unwrap_or_default();
        let peer = query_param(raw_target, "peer")
            .and_then(|s| s.parse::<u8>().ok())
            .unwrap_or(2);
        match state.p2p.host_get_offer(&code, peer) {
            Ok(json) => send_bytes(&mut stream, 200, "OK", "application/json; charset=utf-8", json.as_bytes(), head_only),
            Err(err) => {
                let msg = format!(r#"{{"error":"{}"}}"#, escape_json_str(&err));
                send_bytes(&mut stream, 404, "Not Found", "application/json; charset=utf-8", msg.as_bytes(), head_only);
            }
        }
        return;
    }

    if path_preview == "/__local_api/p2p/apply_answer" && method == "POST" {
        let body = read_http_body(&mut reader, content_length, 128 * 1024);
        match state.p2p.host_apply_answer(&body) {
            Ok(json) => send_bytes(&mut stream, 200, "OK", "application/json; charset=utf-8", json.as_bytes(), false),
            Err(err) => {
                let msg = format!(r#"{{"error":"{}"}}"#, escape_json_str(&err));
                send_bytes(&mut stream, 400, "Bad Request", "application/json; charset=utf-8", msg.as_bytes(), false);
            }
        }
        return;
    }

    if path_preview == "/__local_api/p2p/join_offer" && method == "POST" {
        let body = read_http_body(&mut reader, content_length, 128 * 1024);
        match state.p2p.join_register_offer(&body) {
            Ok(json) => send_bytes(&mut stream, 200, "OK", "application/json; charset=utf-8", json.as_bytes(), false),
            Err(err) => {
                let msg = format!(r#"{{"error":"{}"}}"#, escape_json_str(&err));
                send_bytes(&mut stream, 400, "Bad Request", "application/json; charset=utf-8", msg.as_bytes(), false);
            }
        }
        return;
    }

    if path_preview == "/__local_api/p2p/join_connect" && method == "POST" {
        let body = read_http_body(&mut reader, content_length, 4096);
        match state.p2p.join_flush_host_ice(&body) {
            Ok(json) => send_bytes(&mut stream, 200, "OK", "application/json; charset=utf-8", json.as_bytes(), false),
            Err(err) => {
                let msg = format!(r#"{{"error":"{}"}}"#, escape_json_str(&err));
                send_bytes(&mut stream, 400, "Bad Request", "application/json; charset=utf-8", msg.as_bytes(), false);
            }
        }
        return;
    }

    if path_preview == "/__local_api/p2p/answer" && (method == "GET" || method == "HEAD") {
        let code = query_param(raw_target, "code").unwrap_or_default();
        match state.p2p.join_get_answer(&code) {
            Ok(json) => send_bytes(&mut stream, 200, "OK", "application/json; charset=utf-8", json.as_bytes(), head_only),
            Err(err) => {
                let msg = format!(r#"{{"error":"{}"}}"#, escape_json_str(&err));
                send_bytes(&mut stream, 404, "Not Found", "application/json; charset=utf-8", msg.as_bytes(), head_only);
            }
        }
        return;
    }

    // API nativa de salas de vel.gg/bsz respaldada por P2P local
    if path_preview == "/bsz/rooms" && method == "POST" {
        let body = read_http_body(&mut reader, content_length, 64 * 1024);
        match state.p2p.create_room(&body) {
            Ok(json) => send_bytes(&mut stream, 200, "OK", "application/json; charset=utf-8", json.as_bytes(), false),
            Err(err) => {
                let msg = format!(r#"{{"error":"{}"}}"#, escape_json_str(&err));
                send_bytes(&mut stream, 400, "Bad Request", "application/json; charset=utf-8", msg.as_bytes(), false);
            }
        }
        return;
    }

    if let Some(rest) = path_preview.strip_prefix("/bsz/rooms/") {
        if let Some(code) = rest.strip_suffix("/ice") {
            if !code.is_empty() && !code.contains('/') {
                let ice = state.p2p.ice_servers_json();
                send_bytes(&mut stream, 200, "OK", "application/json; charset=utf-8", ice.as_bytes(), head_only);
                return;
            }
        }
        if !rest.is_empty() && !rest.contains('/') && (method == "GET" || method == "HEAD") {
            if let Some(meta) = state.p2p.get_room_metadata(rest) {
                send_bytes(&mut stream, 200, "OK", "application/json; charset=utf-8", meta.as_bytes(), head_only);
            } else {
                send_bytes(&mut stream, 404, "Not Found", "application/json; charset=utf-8", br#"{"error":"Sala no encontrada"}"#, head_only);
            }
            return;
        }
        send_bytes(&mut stream, 404, "Not Found", "application/json; charset=utf-8", br#"{"error":"Ruta de sala invalida"}"#, head_only);
        return;
    }

    if method != "GET" && method != "HEAD" {
        send_bytes(
            &mut stream,
            405,
            "Method Not Allowed",
            "application/json; charset=utf-8",
            br#"{"error":"Method Not Allowed"}"#,
            false,
        );
        return;
    }

    let decoded_path = percent_decode(path_preview);

    // 1. Scripts inyectados del launcher (__local_ui.js y __local_coop.js)
    if decoded_path == "/bsz/__local_ui.js" {
        send_bytes(
            &mut stream,
            200,
            "OK",
            "application/javascript; charset=utf-8",
            UI_SCRIPT_JS.as_bytes(),
            head_only,
        );
        return;
    }

    if decoded_path == "/bsz/__local_coop.js" {
        if let Some(ref p) = state.coop_js_path {
            if let Ok(bytes) = fs::read(p) {
                send_bytes(
                    &mut stream,
                    200,
                    "OK",
                    "application/javascript; charset=utf-8",
                    &bytes,
                    head_only,
                );
                return;
            }
        }
        send_bytes(&mut stream, 404, "Not Found", "text/plain", b"Not Found", head_only);
        return;
    }

    // 2. Redireccion de raiz "/" a "/bsz/"
    if decoded_path == "/" || decoded_path == "/bsz" {
        let resp = "HTTP/1.1 302 Found\r\nLocation: /bsz/\r\nConnection: close\r\n\r\n";
        let _ = stream.write_all(resp.as_bytes());
        return;
    }

    // 3. Packs del juego (/bsz/<slug>/pack/<rel>, /bsz/pack/<rel>, etc.)
    let pack_candidates = extract_pack_candidates(&decoded_path);
    for (slug, rel) in &pack_candidates {
        if let Some(file_path) = resolve_local_pack_file(&state.data_dir, slug, rel) {
            stream_file(&mut stream, &file_path, range_header.as_deref(), head_only);
            return;
        }
    }
    if is_pack_route(&decoded_path) {
        if state.downloader.is_enabled() {
            for (slug, rel) in &pack_candidates {
                if let Some(file_path) =
                    state.downloader.ensure_pack_file(&state.data_dir, &state.web_root, slug, rel)
                {
                    stream_file(&mut stream, &file_path, range_header.as_deref(), head_only);
                    return;
                }
            }
        }
        eprintln!("[404 PACK] {}", decoded_path);
        send_bytes(&mut stream, 404, "Not Found", "text/plain", b"Pack Not Found", head_only);
        return;
    }

    // 4. Manifiestos reescritos al vuelo para modo archivo directo (sin Brotli ni Opus)
    if decoded_path == "/bsz/manifest.json"
        || (decoded_path.starts_with("/bsz/") && decoded_path.ends_with("/manifest.json"))
    {
        if let Some(manifest_bytes) = serve_local_manifest(state, &decoded_path) {
            send_bytes(
                &mut stream,
                200,
                "OK",
                "application/json; charset=utf-8",
                &manifest_bytes,
                head_only,
            );
            return;
        }
    }

    // 5a. net.js reescrito al vuelo para dar 5 minutos al intercambio manual de Oferta/Respuesta P2P
    if decoded_path == "/bsz/net.js" {
        let net_path = resolve_web_file(&state.web_root, "net.js")
            .or_else(|| state.downloader.ensure_web_file(&state.web_root, "net.js"))
            .unwrap_or_else(|| state.web_root.join("net.js"));
        if let Ok(text) = fs::read_to_string(&net_path) {
            let patched = text
                .replace("timeoutMs = 20000", "timeoutMs = 300000")
                .replace(
                    "pc.onconnectionstatechange = () => { if (pc.connectionState === 'failed') drop(p, DIRECT_FAILURE); };",
                    "pc.onconnectionstatechange = () => {};"
                );
            send_bytes(
                &mut stream,
                200,
                "OK",
                "application/javascript; charset=utf-8",
                patched.as_bytes(),
                head_only,
            );
            return;
        }
    }

    // 5. maps.js reescrito al vuelo para desactivar CDN remoto y apuntar a 127.0.0.1
    if decoded_path == "/bsz/maps.js" {
        let maps_path = resolve_web_file(&state.web_root, "maps.js")
            .or_else(|| state.downloader.ensure_web_file(&state.web_root, "maps.js"))
            .unwrap_or_else(|| state.web_root.join("maps.js"));
        if let Ok(text) = fs::read_to_string(&maps_path) {
            let patched = patch_maps_js(&text, state.port);
            send_bytes(
                &mut stream,
                200,
                "OK",
                "application/javascript; charset=utf-8",
                patched.as_bytes(),
                head_only,
            );
            return;
        }
    }

    // 6. Archivos del shell web bajo /bsz/ (con descarga dinamica si faltan en disco)
    if let Some(rel) = decoded_path.strip_prefix("/bsz/") {
        let resolved = resolve_web_file(&state.web_root, rel)
            .or_else(|| state.downloader.ensure_web_file(&state.web_root, rel));
        if let Some(file_path) = resolved {
            if is_html_file(&file_path) {
                if let Ok(html) = fs::read_to_string(&file_path) {
                    let with_coop = state.inject_coop && state.coop_js_path.is_some();
                    let patched = inject_local_scripts(&html, with_coop);
                    send_bytes(
                        &mut stream,
                        200,
                        "OK",
                        "text/html; charset=utf-8",
                        patched.as_bytes(),
                        head_only,
                    );
                    return;
                }
            }
            stream_file(&mut stream, &file_path, range_header.as_deref(), head_only);
            return;
        }
    }

    send_bytes(&mut stream, 404, "Not Found", "text/plain", b"Not Found", head_only);
}

fn is_pack_route(path: &str) -> bool {
    if path.starts_with("/bsz/pack/")
        || path.starts_with("/bsz/packs/")
        || path.starts_with("/bsz/localpacks/")
        || path.starts_with("/packs/")
        || path.starts_with("/pack/")
    {
        return true;
    }
    if let Some(rest) = path.strip_prefix("/bsz/") {
        if let Some((_, after_slug)) = rest.split_once('/') {
            if after_slug.starts_with("pack/") || after_slug.starts_with("packs/") {
                return true;
            }
        }
    }
    false
}

fn extract_pack_candidates(path: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();

    if let Some(rest) = path.strip_prefix("/bsz/") {
        if let Some((slug, after_slug)) = rest.split_once('/') {
            if let Some(rel) = after_slug
                .strip_prefix("pack/")
                .or_else(|| after_slug.strip_prefix("packs/"))
            {
                if !slug.is_empty() && !rel.is_empty() {
                    out.push((slug.to_string(), rel.to_string()));
                }
            }
        }
    }

    let prefixes = [
        "/bsz/pack/",
        "/bsz/packs/",
        "/bsz/localpacks/",
        "/packs/",
        "/pack/",
    ];
    for prefix in &prefixes {
        if let Some(rest) = path.strip_prefix(prefix) {
            if !rest.is_empty() {
                out.push(("five".to_string(), rest.to_string()));
                if let Some((slug, rel)) = rest.split_once('/') {
                    if !slug.is_empty() && !rel.is_empty() {
                        out.push((slug.to_string(), rel.to_string()));
                    }
                }
            }
        }
    }

    out
}

fn resolve_local_pack_file(data_dir: &Path, slug: &str, rel: &str) -> Option<PathBuf> {
    if !is_safe_rel_path(slug) || !is_safe_rel_path(rel) {
        return None;
    }

    let mut map_specific = data_dir.join("maps").join(slug);
    for seg in rel.split('/').filter(|s| !s.is_empty()) {
        map_specific.push(seg);
    }
    if map_specific.is_file() {
        return Some(map_specific);
    }

    let mut shared = data_dir.join("game");
    for seg in rel.split('/').filter(|s| !s.is_empty()) {
        shared.push(seg);
    }
    if shared.is_file() {
        return Some(shared);
    }

    None
}

fn resolve_web_file(web_root: &Path, rel: &str) -> Option<PathBuf> {
    if rel.is_empty() || rel.ends_with('/') {
        let mut p = web_root.to_path_buf();
        for seg in rel.split('/').filter(|s| !s.is_empty()) {
            if seg == ".." || seg == "." {
                return None;
            }
            p.push(seg);
        }
        p.push("index.html");
        return if p.is_file() { Some(p) } else { None };
    }

    if !is_safe_rel_path(rel) {
        return None;
    }

    let mut exact = web_root.to_path_buf();
    for seg in rel.split('/').filter(|s| !s.is_empty()) {
        exact.push(seg);
    }
    if exact.is_file() {
        return Some(exact);
    }

    let html_fallback = PathBuf::from(format!("{}.html", exact.to_string_lossy()));
    if html_fallback.is_file() {
        return Some(html_fallback);
    }

    None
}

fn is_safe_rel_path(rel: &str) -> bool {
    !rel.contains('\\') && !rel.contains(':') && rel.split('/').all(|seg| seg != "..")
}

fn is_html_file(path: &Path) -> bool {
    matches!(
        path.extension()
            .and_then(|e| e.to_str())
            .map(|s| s.to_ascii_lowercase())
            .as_deref(),
        Some("html") | Some("htm")
    )
}

fn inject_local_scripts(html: &str, include_coop: bool) -> String {
    let mut tags = String::from("<script src=\"/bsz/__local_ui.js\"></script>");
    if include_coop {
        tags.push_str("<script src=\"/bsz/__local_coop.js\"></script>");
    }

    if let Some(pos) = html.find("<head>").or_else(|| html.find("<HEAD>")) {
        let mut out = String::with_capacity(html.len() + tags.len() + 8);
        out.push_str(&html[..pos + 6]);
        out.push_str(&tags);
        out.push_str(&html[pos + 6..]);
        out
    } else {
        format!("{}{}", tags, html)
    }
}

fn patch_maps_js(src: &str, port: u16) -> String {
    let local_origin = format!("http://127.0.0.1:{}", port);
    let mut out = src.replace("https://vel.gg", &local_origin);

    let mut result = String::with_capacity(out.len());
    let mut rest = out.as_str();
    while let Some(pos) = rest.find("https://") {
        result.push_str(&rest[..pos]);
        let tail = &rest[pos..];
        let after_scheme = &tail[8..];
        let rel_end = after_scheme
            .find(|c: char| c == '/' || c == '\'' || c == '"' || c == '`' || c.is_whitespace())
            .unwrap_or(after_scheme.len());
        let end = 8 + rel_end;
        let host_part = &after_scheme[..rel_end];
        let host_l = host_part.to_ascii_lowercase();
        if host_l.ends_with(".vel.gg")
            || host_l == "vel.gg"
            || host_l.ends_with(".r2.dev")
            || host_l.contains("cdn")
        {
            result.push_str(&local_origin);
            rest = &tail[end..];
        } else {
            result.push_str("https://");
            rest = &tail[8..];
        }
    }
    result.push_str(rest);
    out = result;

    out = out.replace("export const packCdn =", "const __orig_packCdn =");
    if out.contains("const __orig_packCdn =") {
        out.push_str("\nexport const packCdn = null;\n");
    }
    out
}

// =============================================================================
// Reescritura de manifest.json para modo local directo (sin Brotli ni Opus)
// =============================================================================

fn serve_local_manifest(state: &ServerState, req_path: &str) -> Option<Vec<u8>> {
    let rel = req_path.strip_prefix("/bsz/")?;
    let local_manifest = resolve_web_file(&state.web_root, rel)
        .or_else(|| {
            if rel == "five/manifest.json" {
                resolve_web_file(&state.web_root, "manifest.json")
            } else {
                None
            }
        })
        .or_else(|| {
            let target = if rel == "five/manifest.json" {
                "manifest.json"
            } else {
                rel
            };
            state.downloader.ensure_web_file(&state.web_root, target)
        })?;

    let text = fs::read_to_string(&local_manifest).ok()?;
    let mut root = parse_json(&text).ok()?;

    let mut new_total: u64 = 0;
    if let Some(JsonVal::Arr(ref mut files)) = root.get_mut("files") {
        for item in files.iter_mut() {
            if let JsonVal::Obj(ref mut pairs) = *item {
                let fallback_info = {
                    let has_opus = pairs.iter().any(|(k, _)| k == "opus");
                    if has_opus {
                        pairs.iter().find(|(k, _)| k == "fallback").and_then(|(_, v)| {
                            Some((v.get_u64("size")?, v.get_str("sha256")?.to_string()))
                        })
                    } else {
                        None
                    }
                };

                if let Some((fb_size, fb_sha)) = fallback_info {
                    for (k, v) in pairs.iter_mut() {
                        if k == "size" {
                            *v = JsonVal::Num(fb_size);
                        } else if k == "sha256" {
                            *v = JsonVal::Str(fb_sha.clone());
                        }
                    }
                }

                pairs.retain(|(k, _)| k != "br" && k != "opus" && k != "fallback" && k != "dxs");

                if let Some((_, JsonVal::Num(sz))) = pairs.iter().find(|(k, _)| k == "size") {
                    new_total += *sz;
                }
            }
        }
    }

    if let JsonVal::Obj(ref mut pairs) = root {
        for (k, v) in pairs.iter_mut() {
            if k == "total_bytes" {
                *v = JsonVal::Num(new_total);
            } else if k == "transport" {
                *v = JsonVal::Obj(vec![
                    ("encoding".to_string(), JsonVal::Str("none".to_string())),
                    ("chunk".to_string(), JsonVal::Num(0)),
                ]);
            }
        }
    }

    let mut out = String::new();
    write_json(&root, &mut out);
    Some(out.into_bytes())
}

// =============================================================================
// Envio HTTP y streaming de archivos con soporte Range (206 Partial Content)
// =============================================================================

fn stream_file(stream: &mut TcpStream, path: &Path, range_hdr: Option<&str>, head_only: bool) {
    let mut file = match File::open(path) {
        Ok(f) => f,
        Err(_) => {
            send_bytes(stream, 404, "Not Found", "text/plain", b"Not Found", head_only);
            return;
        }
    };

    let total_len = match file.metadata() {
        Ok(m) => m.len(),
        Err(_) => return,
    };
    let mime = guess_mime(path);

    let (status_code, status_text, start, end) = match range_hdr.and_then(|r| parse_range(r, total_len)) {
        Some((s, e)) => (206, "Partial Content", s, e),
        None => (200, "OK", 0, total_len.saturating_sub(1)),
    };

    let content_len = if total_len == 0 { 0 } else { end - start + 1 };

    let mut header = format!(
        "HTTP/1.1 {} {}\r\n\
         Content-Type: {}\r\n\
         Content-Length: {}\r\n\
         Accept-Ranges: bytes\r\n\
         Access-Control-Allow-Origin: *\r\n\
         Cross-Origin-Opener-Policy: same-origin\r\n\
         Cross-Origin-Embedder-Policy: require-corp\r\n\
         Cross-Origin-Resource-Policy: same-origin\r\n\
         Cache-Control: no-store\r\n",
        status_code, status_text, mime, content_len
    );
    if status_code == 206 {
        header.push_str(&format!("Content-Range: bytes {}-{}/{}\r\n", start, end, total_len));
    }
    header.push_str("Connection: close\r\n\r\n");

    if stream.write_all(header.as_bytes()).is_err() || head_only || content_len == 0 {
        return;
    }

    if start > 0 && file.seek(SeekFrom::Start(start)).is_err() {
        return;
    }

    let mut remaining = content_len;
    let mut buf = vec![0u8; 256 * 1024];
    while remaining > 0 {
        let to_read = (remaining as usize).min(buf.len());
        match file.read(&mut buf[..to_read]) {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                if stream.write_all(&buf[..n]).is_err() {
                    break;
                }
                remaining -= n as u64;
            }
        }
    }
}

fn send_bytes(
    stream: &mut TcpStream,
    code: u16,
    reason: &str,
    mime: &str,
    body: &[u8],
    head_only: bool,
) {
    let header = format!(
        "HTTP/1.1 {} {}\r\n\
         Content-Type: {}\r\n\
         Content-Length: {}\r\n\
         Accept-Ranges: bytes\r\n\
         Access-Control-Allow-Origin: *\r\n\
         Cross-Origin-Opener-Policy: same-origin\r\n\
         Cross-Origin-Embedder-Policy: require-corp\r\n\
         Cross-Origin-Resource-Policy: same-origin\r\n\
         Cache-Control: no-store\r\n\
         Connection: close\r\n\r\n",
        code,
        reason,
        mime,
        body.len()
    );
    if stream.write_all(header.as_bytes()).is_ok() && !head_only {
        let _ = stream.write_all(body);
    }
}

fn parse_range(hdr: &str, total: u64) -> Option<(u64, u64)> {
    if total == 0 {
        return None;
    }
    let spec = hdr.strip_prefix("bytes=")?;
    let first = spec.split(',').next()?.trim();
    let (a, b) = first.split_once('-')?;
    let start = a.parse::<u64>().ok()?;
    let end = if b.is_empty() {
        total - 1
    } else {
        b.parse::<u64>().ok()?.min(total - 1)
    };
    if start <= end && start < total {
        Some((start, end))
    } else {
        None
    }
}

fn guess_mime(path: &Path) -> &'static str {
    match path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .as_deref()
    {
        Some("html") | Some("htm") => "text/html; charset=utf-8",
        Some("js") | Some("mjs") | Some("cjs") => "application/javascript; charset=utf-8",
        Some("css") => "text/css; charset=utf-8",
        Some("json") | Some("webmanifest") => "application/json; charset=utf-8",
        Some("wasm") => "application/wasm",
        Some("webp") => "image/webp",
        Some("png") => "image/png",
        Some("jpg") | Some("jpeg") => "image/jpeg",
        Some("svg") => "image/svg+xml",
        Some("ico") => "image/x-icon",
        Some("webm") => "video/webm",
        Some("mp4") => "video/mp4",
        Some("woff2") => "font/woff2",
        Some("woff") => "font/woff",
        Some("txt") => "text/plain; charset=utf-8",
        _ => "application/octet-stream",
    }
}

fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let Ok(hex) = std::str::from_utf8(&bytes[i + 1..i + 3]) {
                if let Ok(val) = u8::from_str_radix(hex, 16) {
                    out.push(val);
                    i += 3;
                    continue;
                }
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).to_string()
}

fn escape_json_str(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            other => out.push(other),
        }
    }
    out
}

// =============================================================================
// Parser y serializador JSON ligero (std-only)
// =============================================================================

enum JsonVal {
    Null,
    Bool(bool),
    Num(u64),
    Str(String),
    Arr(Vec<JsonVal>),
    Obj(Vec<(String, JsonVal)>),
}

impl JsonVal {
    fn get(&self, key: &str) -> Option<&JsonVal> {
        if let JsonVal::Obj(ref pairs) = *self {
            pairs.iter().find(|(k, _)| k == key).map(|(_, v)| v)
        } else {
            None
        }
    }

    fn get_mut(&mut self, key: &str) -> Option<&mut JsonVal> {
        if let JsonVal::Obj(ref mut pairs) = *self {
            pairs.iter_mut().find(|(k, _)| k == key).map(|(_, v)| v)
        } else {
            None
        }
    }

    fn get_str(&self, key: &str) -> Option<&str> {
        match self.get(key) {
            Some(JsonVal::Str(ref s)) => Some(s.as_str()),
            _ => None,
        }
    }

    fn get_u64(&self, key: &str) -> Option<u64> {
        match self.get(key) {
            Some(JsonVal::Num(n)) => Some(*n),
            _ => None,
        }
    }
}

struct JsonParser<'a> {
    bytes: &'a [u8],
    pos: usize,
}

fn parse_json(text: &str) -> Result<JsonVal, String> {
    let mut p = JsonParser {
        bytes: text.as_bytes(),
        pos: 0,
    };
    p.skip_ws();
    p.parse_value()
}

impl<'a> JsonParser<'a> {
    fn skip_ws(&mut self) {
        while self.pos < self.bytes.len() && self.bytes[self.pos].is_ascii_whitespace() {
            self.pos += 1;
        }
    }

    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    fn parse_value(&mut self) -> Result<JsonVal, String> {
        self.skip_ws();
        match self.peek() {
            Some(b'{') => self.parse_object(),
            Some(b'[') => self.parse_array(),
            Some(b'"') => self.parse_string().map(JsonVal::Str),
            Some(b't') => {
                if self.bytes[self.pos..].starts_with(b"true") {
                    self.pos += 4;
                    Ok(JsonVal::Bool(true))
                } else {
                    Err("JSON invalido".to_string())
                }
            }
            Some(b'f') => {
                if self.bytes[self.pos..].starts_with(b"false") {
                    self.pos += 5;
                    Ok(JsonVal::Bool(false))
                } else {
                    Err("JSON invalido".to_string())
                }
            }
            Some(b'n') => {
                if self.bytes[self.pos..].starts_with(b"null") {
                    self.pos += 4;
                    Ok(JsonVal::Null)
                } else {
                    Err("JSON invalido".to_string())
                }
            }
            Some(c) if c == b'-' || c.is_ascii_digit() => self.parse_number(),
            _ => Err("JSON inesperado".to_string()),
        }
    }

    fn parse_object(&mut self) -> Result<JsonVal, String> {
        self.pos += 1;
        let mut pairs = Vec::new();
        loop {
            self.skip_ws();
            if self.peek() == Some(b'}') {
                self.pos += 1;
                return Ok(JsonVal::Obj(pairs));
            }
            let key = self.parse_string()?;
            self.skip_ws();
            if self.peek() != Some(b':') {
                return Err("Se esperaba ':'".to_string());
            }
            self.pos += 1;
            let val = self.parse_value()?;
            pairs.push((key, val));
            self.skip_ws();
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b'}') => {
                    self.pos += 1;
                    return Ok(JsonVal::Obj(pairs));
                }
                _ => return Err("Se esperaba ',' o '}'".to_string()),
            }
        }
    }

    fn parse_array(&mut self) -> Result<JsonVal, String> {
        self.pos += 1;
        let mut items = Vec::new();
        loop {
            self.skip_ws();
            if self.peek() == Some(b']') {
                self.pos += 1;
                return Ok(JsonVal::Arr(items));
            }
            items.push(self.parse_value()?);
            self.skip_ws();
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b']') => {
                    self.pos += 1;
                    return Ok(JsonVal::Arr(items));
                }
                _ => return Err("Se esperaba ',' o ']'".to_string()),
            }
        }
    }

    fn parse_string(&mut self) -> Result<String, String> {
        if self.peek() != Some(b'"') {
            return Err("Se esperaba '\"'".to_string());
        }
        self.pos += 1;
        let mut out = String::new();
        while self.pos < self.bytes.len() {
            let b = self.bytes[self.pos];
            self.pos += 1;
            if b == b'"' {
                return Ok(out);
            }
            if b == b'\\' {
                if self.pos >= self.bytes.len() {
                    return Err("Escape truncado".to_string());
                }
                let esc = self.bytes[self.pos];
                self.pos += 1;
                match esc {
                    b'"' => out.push('"'),
                    b'\\' => out.push('\\'),
                    b'/' => out.push('/'),
                    b'n' => out.push('\n'),
                    b'r' => out.push('\r'),
                    b't' => out.push('\t'),
                    b'b' => out.push('\u{0008}'),
                    b'f' => out.push('\u{000C}'),
                    b'u' => {
                        if self.pos + 4 <= self.bytes.len() {
                            if let Ok(hex) = std::str::from_utf8(&self.bytes[self.pos..self.pos + 4]) {
                                if let Ok(cp) = u32::from_str_radix(hex, 16) {
                                    if let Some(ch) = char::from_u32(cp) {
                                        out.push(ch);
                                    }
                                }
                            }
                            self.pos += 4;
                        }
                    }
                    other => out.push(other as char),
                }
            } else if b < 0x80 {
                out.push(b as char);
            } else {
                let start = self.pos - 1;
                while self.pos < self.bytes.len() && (self.bytes[self.pos] & 0xC0) == 0x80 {
                    self.pos += 1;
                }
                let chunk = std::str::from_utf8(&self.bytes[start..self.pos]).unwrap_or("");
                out.push_str(chunk);
            }
        }
        Err("Cadena sin cerrar".to_string())
    }

    fn parse_number(&mut self) -> Result<JsonVal, String> {
        let start = self.pos;
        if self.peek() == Some(b'-') {
            self.pos += 1;
        }
        while let Some(c) = self.peek() {
            if c.is_ascii_digit() || c == b'.' || c == b'e' || c == b'E' || c == b'+' || c == b'-' {
                self.pos += 1;
            } else {
                break;
            }
        }
        let s = std::str::from_utf8(&self.bytes[start..self.pos]).unwrap_or("0");
        let n = s.parse::<u64>().unwrap_or(0);
        Ok(JsonVal::Num(n))
    }
}

fn write_json(val: &JsonVal, out: &mut String) {
    match val {
        JsonVal::Null => out.push_str("null"),
        JsonVal::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        JsonVal::Num(n) => out.push_str(&n.to_string()),
        JsonVal::Str(s) => {
            out.push('"');
            out.push_str(&escape_json_str(s));
            out.push('"');
        }
        JsonVal::Arr(items) => {
            out.push('[');
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                write_json(item, out);
            }
            out.push(']');
        }
        JsonVal::Obj(pairs) => {
            out.push('{');
            for (i, (k, v)) in pairs.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                out.push('"');
                out.push_str(&escape_json_str(k));
                out.push_str("\":");
                write_json(v, out);
            }
            out.push('}');
        }
    }
}
