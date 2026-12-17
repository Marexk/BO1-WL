// Descarga dinamica bajo demanda (on-demand) para bo1.exe
// -----------------------------------------------------------------------------
// Permite arrancar bo1.exe sin tener la carpeta data/ descargada previamente:
//   - Los archivos del shell web (/bsz/...) se descargan de https://vel.gg/bsz/
//     la primera vez que el juego los pide y quedan cacheados en ./data/vel.gg/bsz/.
//   - Los packs del juego (/bsz/<slug>/pack/...) se descargan por archivo segun
//     el manifest.json del mapa elegido (ensamblando partes .br con curl --compressed)
//     y se guardan en ./data/game/ (compartidos) o ./data/maps/<slug>/ (por mapa).

use std::collections::HashMap;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use crate::{parse_json, JsonVal};

const ORIGIN: &str = "https://vel.gg";
const BASE_PATH: &str = "/bsz/";
const CDN_ORIGIN: &str = "https://cdn.vel.gg";
const REFERER: &str = "https://vel.gg/bsz/";
const USER_AGENT: &str =
    "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36";

const MAP_SLUGS: &[&str] = &[
    "five",
    "kino",
    "riese",
    "nacht",
    "verruckt",
    "shinonuma",
    "ascension",
    "cotd",
    "shangrila",
    "moon",
];

#[derive(Clone)]
struct ManifestEntry {
    size: u64,
    sha256: String,
    br_parts: usize,
    suffix: String,
}

struct FetchResult {
    http_code: u16,
    content_type: String,
}

pub struct DynamicDownloader {
    enabled: bool,
    cdn_down: AtomicBool,
    // Candado por ruta para evitar descargas duplicadas en paralelo del mismo archivo
    file_locks: Mutex<HashMap<String, Arc<Mutex<()>>>>,
    // Cache en memoria de entradas de manifest por slug: slug -> (path -> ManifestEntry)
    manifest_cache: Mutex<HashMap<String, HashMap<String, ManifestEntry>>>,
}

impl DynamicDownloader {
    pub fn new(enabled: bool) -> Self {
        if enabled {
            let (curl_ok, has_brotli) = check_curl_features();
            if !curl_ok {
                eprintln!("[DL] AVISO: no se encontro 'curl' en el PATH; la descarga dinamica no funcionara.");
            } else if !has_brotli {
                eprintln!("[DL] AVISO: curl no reporta soporte 'brotli'; algunos packs comprimidos podrian fallar.");
            }
        }
        Self {
            enabled,
            cdn_down: AtomicBool::new(false),
            file_locks: Mutex::new(HashMap::new()),
            manifest_cache: Mutex::new(HashMap::new()),
        }
    }

    pub fn is_enabled(&self) -> bool {
        self.enabled
    }

    fn lock_for(&self, key: &str) -> Arc<Mutex<()>> {
        let mut map = self.file_locks.lock().unwrap();
        map.entry(key.to_string())
            .or_insert_with(|| Arc::new(Mutex::new(())))
            .clone()
    }

    /// Garantiza que un archivo del shell web (/bsz/<rel>) exista en data/vel.gg/bsz/.
    /// Si falta, lo descarga bajo demanda desde https://vel.gg/bsz/ y lo guarda en disco.
    pub fn ensure_web_file(&self, web_root: &Path, rel: &str) -> Option<PathBuf> {
        if !self.enabled {
            return None;
        }
        if rel.contains('\\') || rel.contains(':') || rel.split('/').any(|s| s == "..") {
            return None;
        }

        let (remote_rel, dest_path, expect_html) = resolve_web_target(web_root, rel);
        let key = format!("web:{}", dest_path.to_string_lossy());
        let file_lock = self.lock_for(&key);
        let _guard = file_lock.lock().unwrap();

        if dest_path.is_file() {
            if let Ok(m) = fs::metadata(&dest_path) {
                if m.len() > 0 {
                    return Some(dest_path);
                }
            }
        }

        if let Some(parent) = dest_path.parent() {
            let _ = fs::create_dir_all(parent);
        }

        let url = format!("{}{}{}", ORIGIN, BASE_PATH, remote_rel);
        match download_file_with_retries(&url, &dest_path) {
            Ok(res) if res.http_code >= 200 && res.http_code < 300 => {
                // Evitar guardar fallbacks SPA HTML como archivos JS/WASM/JSON/imagen
                if !expect_html && res.content_type.contains("text/html") {
                    let _ = fs::remove_file(&dest_path);
                    return None;
                }
                let sz = fs::metadata(&dest_path).map(|m| m.len()).unwrap_or(0);
                if sz == 0 {
                    let _ = fs::remove_file(&dest_path);
                    return None;
                }
                println!("[DL WEB ] {} ({})", remote_rel, format_bytes(sz));
                Some(dest_path)
            }
            Ok(res) => {
                let _ = fs::remove_file(&dest_path);
                if res.http_code != 404 {
                    eprintln!("[DL WEB ] Error HTTP {} en {}", res.http_code, url);
                }
                None
            }
            Err(err) => {
                let _ = fs::remove_file(&dest_path);
                eprintln!("[DL WEB ] Fallo {}: {}", url, err);
                None
            }
        }
    }

    /// Garantiza que un archivo de pack del juego (/bsz/<slug>/pack/<rel>) exista localmente.
    /// Si falta, consulta el manifest del mapa y lo descarga (ensamblando .br si aplica).
    pub fn ensure_pack_file(
        &self,
        data_dir: &Path,
        web_root: &Path,
        slug: &str,
        rel: &str,
    ) -> Option<PathBuf> {
        if !self.enabled {
            return None;
        }
        if slug.is_empty()
            || rel.is_empty()
            || slug.contains('\\')
            || rel.contains('\\')
            || rel.contains(':')
            || rel.split('/').any(|s| s == "..")
        {
            return None;
        }

        let dest_path = choose_pack_dest(data_dir, slug, rel);
        let key = format!("pack:{}", dest_path.to_string_lossy());
        let file_lock = self.lock_for(&key);
        let _guard = file_lock.lock().unwrap();

        // Revisar si ya existe en disco (propio o compartido)
        if let Some(existing) = find_existing_pack(data_dir, slug, rel) {
            return Some(existing);
        }

        if let Some(parent) = dest_path.parent() {
            if fs::create_dir_all(parent).is_err() {
                return None;
            }
        }

        let entry_opt = self.lookup_manifest_entry(web_root, slug, rel);
        let res = match entry_opt {
            Some(ref entry) if entry.br_parts > 0 => {
                self.download_multipart_pack(slug, rel, entry, &dest_path)
            }
            Some(ref entry) => self.download_single_pack(slug, rel, Some(entry), &dest_path),
            None => self.download_single_pack(slug, rel, None, &dest_path),
        };

        match res {
            Ok(bytes) => {
                println!("[DL PACK] [{}] {} ({})", slug, rel, format_bytes(bytes));
                Some(dest_path)
            }
            Err(err) => {
                eprintln!("[DL PACK] Error [{}] {}: {}", slug, rel, err);
                None
            }
        }
    }

    fn lookup_manifest_entry(
        &self,
        web_root: &Path,
        slug: &str,
        rel: &str,
    ) -> Option<ManifestEntry> {
        // 1. Revisar cache en memoria
        {
            let cache = self.manifest_cache.lock().unwrap();
            if let Some(map_entries) = cache.get(slug) {
                if let Some(e) = map_entries.get(rel) {
                    return Some(e.clone());
                }
            }
        }

        // 2. Cargar (o descargar bajo demanda) el manifest.json del mapa
        let manifest_rel = if slug == "five" {
            "manifest.json".to_string()
        } else {
            format!("{}/manifest.json", slug)
        };
        let manifest_path = {
            let candidate = web_root.join(&manifest_rel);
            if candidate.is_file() {
                Some(candidate)
            } else {
                self.ensure_web_file(web_root, &manifest_rel)
            }
        }?;

        let text = fs::read_to_string(&manifest_path).ok()?;
        let parsed = parse_manifest_entries(&text)?;
        let found = parsed.get(rel).cloned();

        {
            let mut cache = self.manifest_cache.lock().unwrap();
            cache.insert(slug.to_string(), parsed);
        }

        found
    }

    fn download_single_pack(
        &self,
        slug: &str,
        rel: &str,
        entry: Option<&ManifestEntry>,
        dest_path: &Path,
    ) -> Result<u64, String> {
        let suffix = entry.map(|e| e.suffix.as_str()).unwrap_or("");
        let sha = entry.map(|e| e.sha256.as_str()).unwrap_or("");
        let expected_size = entry.map(|e| e.size);

        let urls = self.build_candidate_urls(slug, rel, suffix, sha, None);
        let mut last_err = String::from("sin URL valida");

        for (url, is_cdn) in urls {
            match download_file_with_retries(&url, dest_path) {
                Ok(res)
                    if res.http_code >= 200
                        && res.http_code < 300
                        && !res.content_type.contains("text/html") =>
                {
                    let got = fs::metadata(dest_path).map(|m| m.len()).unwrap_or(0);
                    if let Some(exp) = expected_size {
                        if suffix.is_empty() && got != exp {
                            let _ = fs::remove_file(dest_path);
                            last_err = format!("tamano {} != esperado {}", got, exp);
                            if is_cdn {
                                self.cdn_down.store(true, Ordering::Relaxed);
                            }
                            continue;
                        }
                    }
                    if got == 0 {
                        let _ = fs::remove_file(dest_path);
                        last_err = "archivo vacio".to_string();
                        continue;
                    }
                    return Ok(got);
                }
                Ok(res) => {
                    let _ = fs::remove_file(dest_path);
                    last_err = format!("HTTP {} ({})", res.http_code, url);
                    if is_cdn && res.http_code >= 500 {
                        self.cdn_down.store(true, Ordering::Relaxed);
                    }
                }
                Err(e) => {
                    let _ = fs::remove_file(dest_path);
                    last_err = e;
                    if is_cdn {
                        self.cdn_down.store(true, Ordering::Relaxed);
                    }
                }
            }
        }

        Err(last_err)
    }

    fn download_multipart_pack(
        &self,
        slug: &str,
        rel: &str,
        entry: &ManifestEntry,
        dest_path: &Path,
    ) -> Result<u64, String> {
        let mut assembled_os = dest_path.as_os_str().to_os_string();
        assembled_os.push(".assembling");
        let assembled_path = PathBuf::from(assembled_os);

        let mut out_file = OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .open(&assembled_path)
            .map_err(|e| format!("no se pudo crear temporal: {}", e))?;

        let mut total_written: u64 = 0;

        for part_idx in 0..entry.br_parts {
            let mut part_os = dest_path.as_os_str().to_os_string();
            part_os.push(format!(".part{}", part_idx));
            let part_path = PathBuf::from(part_os);

            let urls = self.build_candidate_urls(
                slug,
                rel,
                &entry.suffix,
                &entry.sha256,
                Some(part_idx),
            );
            let mut part_ok = false;
            let mut last_err = String::new();

            for (url, is_cdn) in urls {
                match download_file_with_retries(&url, &part_path) {
                    Ok(res)
                        if res.http_code >= 200
                            && res.http_code < 300
                            && !res.content_type.contains("text/html") =>
                    {
                        part_ok = true;
                        break;
                    }
                    Ok(res) => {
                        let _ = fs::remove_file(&part_path);
                        last_err = format!("parte {} HTTP {}", part_idx, res.http_code);
                        if is_cdn && res.http_code >= 500 {
                            self.cdn_down.store(true, Ordering::Relaxed);
                        }
                    }
                    Err(e) => {
                        let _ = fs::remove_file(&part_path);
                        last_err = format!("parte {} {}", part_idx, e);
                        if is_cdn {
                            self.cdn_down.store(true, Ordering::Relaxed);
                        }
                    }
                }
            }

            if !part_ok {
                let _ = fs::remove_file(&assembled_path);
                return Err(last_err);
            }

            let mut pf = File::open(&part_path)
                .map_err(|e| format!("error abriendo parte {}: {}", part_idx, e))?;
            let copied = io::copy(&mut pf, &mut out_file)
                .map_err(|e| format!("error ensamblando parte {}: {}", part_idx, e))?;
            total_written += copied;
            drop(pf);
            let _ = fs::remove_file(&part_path);
        }

        let _ = out_file.flush();
        drop(out_file);

        if entry.suffix.is_empty() && total_written != entry.size {
            let _ = fs::remove_file(&assembled_path);
            return Err(format!(
                "tamano ensamblado {} != esperado {}",
                total_written, entry.size
            ));
        }

        if dest_path.exists() {
            let _ = fs::remove_file(dest_path);
        }
        fs::rename(&assembled_path, dest_path)
            .map_err(|e| format!("error moviendo archivo final: {}", e))?;

        Ok(total_written)
    }

    fn build_candidate_urls(
        &self,
        slug: &str,
        rel: &str,
        suffix: &str,
        sha256: &str,
        part: Option<usize>,
    ) -> Vec<(String, bool)> {
        let encoded = format!("{}{}", encode_rel_path(rel), suffix);
        let mut urls = Vec::new();

        if !self.cdn_down.load(Ordering::Relaxed) {
            let v_q = if sha256.len() >= 16 {
                format!("?v={}", &sha256[..16])
            } else if !sha256.is_empty() {
                format!("?v={}", sha256)
            } else {
                String::new()
            };
            let cdn_url = match part {
                Some(k) => format!("{}/packs/{}/{}.br/{}{}", CDN_ORIGIN, slug, encoded, k, v_q),
                None => format!("{}/packs/{}/{}{}", CDN_ORIGIN, slug, encoded, v_q),
            };
            urls.push((cdn_url, true));
        }

        // Respaldos en el Worker de vel.gg
        let worker_bases: Vec<String> = if slug == "five" {
            vec![
                format!("{}{}pack/", ORIGIN, BASE_PATH),
                format!("{}{}packs/five/", ORIGIN, BASE_PATH),
            ]
        } else {
            vec![
                format!("{}{}{}/pack/", ORIGIN, BASE_PATH, slug),
                format!("{}{}packs/{}/", ORIGIN, BASE_PATH, slug),
            ]
        };

        for base in worker_bases {
            let u = match part {
                Some(k) => format!("{}{}?part={}", base, encoded, k),
                None => format!("{}{}", base, encoded),
            };
            urls.push((u, false));
        }

        urls
    }
}

fn resolve_web_target(web_root: &Path, rel: &str) -> (String, PathBuf, bool) {
    let trimmed = rel.trim_start_matches('/');
    if trimmed.is_empty() || trimmed.ends_with('/') {
        let mut dest = web_root.to_path_buf();
        for seg in trimmed.split('/').filter(|s| !s.is_empty()) {
            dest.push(seg);
        }
        dest.push("index.html");
        return (trimmed.to_string(), dest, true);
    }

    let is_map_slug = MAP_SLUGS.contains(&trimmed);
    let last_seg = trimmed.rsplit('/').next().unwrap_or(trimmed);
    let has_ext = last_seg.contains('.') && !last_seg.ends_with('.');

    let mut dest = web_root.to_path_buf();
    for seg in trimmed.split('/').filter(|s| !s.is_empty()) {
        dest.push(seg);
    }

    if is_map_slug || !has_ext {
        let html_dest = PathBuf::from(format!("{}.html", dest.to_string_lossy()));
        (trimmed.to_string(), html_dest, true)
    } else {
        let expect_html = trimmed.ends_with(".html") || trimmed.ends_with(".htm");
        (trimmed.to_string(), dest, expect_html)
    }
}

fn is_map_specific_pack_rel(rel: &str) -> bool {
    let lower = rel.to_ascii_lowercase();
    lower.starts_with("zone/")
        || lower.starts_with("web-manifest")
        || lower.contains("zombie_")
}

fn choose_pack_dest(data_dir: &Path, slug: &str, rel: &str) -> PathBuf {
    let mut p = if is_map_specific_pack_rel(rel) {
        data_dir.join("maps").join(slug)
    } else {
        data_dir.join("game")
    };
    for seg in rel.split('/').filter(|s| !s.is_empty()) {
        p.push(seg);
    }
    p
}

fn find_existing_pack(data_dir: &Path, slug: &str, rel: &str) -> Option<PathBuf> {
    let mut map_p = data_dir.join("maps").join(slug);
    for seg in rel.split('/').filter(|s| !s.is_empty()) {
        map_p.push(seg);
    }
    if map_p.is_file() && fs::metadata(&map_p).map(|m| m.len() > 0).unwrap_or(false) {
        return Some(map_p);
    }

    let mut game_p = data_dir.join("game");
    for seg in rel.split('/').filter(|s| !s.is_empty()) {
        game_p.push(seg);
    }
    if game_p.is_file() && fs::metadata(&game_p).map(|m| m.len() > 0).unwrap_or(false) {
        return Some(game_p);
    }

    None
}

fn parse_manifest_entries(text: &str) -> Option<HashMap<String, ManifestEntry>> {
    let val = parse_json(text).ok()?;
    let mut map = HashMap::new();

    for key in ["files", "streams"] {
        if let Some(JsonVal::Arr(ref items)) = val.get(key) {
            for item in items {
                if let Some((path, entry)) = parse_single_entry(item) {
                    map.insert(path, entry);
                }
            }
        }
    }

    Some(map)
}

fn parse_single_entry(item: &JsonVal) -> Option<(String, ManifestEntry)> {
    let path = item.get_str("path")?.to_string();

    if item.get("opus").is_some() {
        if let Some(fb) = item.get("fallback") {
            let size = fb.get_u64("size")?;
            let sha256 = fb.get_str("sha256")?.to_string();
            let br_parts = match fb.get("br") {
                Some(JsonVal::Arr(ref a)) => a.len(),
                _ => 0,
            };
            return Some((
                path,
                ManifestEntry {
                    size,
                    sha256,
                    br_parts,
                    suffix: String::new(),
                },
            ));
        }
    }

    let size = item.get_u64("size")?;
    let sha256 = item.get_str("sha256")?.to_string();
    let br_parts = match item.get("br") {
        Some(JsonVal::Arr(ref a)) => a.len(),
        _ => 0,
    };
    let suffix = if item.get("dxs").is_some() {
        ".dxs".to_string()
    } else {
        String::new()
    };

    Some((
        path,
        ManifestEntry {
            size,
            sha256,
            br_parts,
            suffix,
        },
    ))
}

fn check_curl_features() -> (bool, bool) {
    match Command::new("curl").arg("--version").output() {
        Ok(out) if out.status.success() => {
            let text = String::from_utf8_lossy(&out.stdout).to_ascii_lowercase();
            (true, text.contains("brotli"))
        }
        _ => (false, false),
    }
}

fn download_file_with_retries(url: &str, dest: &Path) -> Result<FetchResult, String> {
    let mut dl_os = dest.as_os_str().to_os_string();
    dl_os.push(".dl");
    let tmp_path = PathBuf::from(dl_os);

    let max_attempts = 3;
    let mut last_err = String::new();

    for attempt in 1..=max_attempts {
        match run_curl(url, &tmp_path) {
            Ok(res) => {
                if res.http_code == 429 || res.http_code >= 500 {
                    last_err = format!("HTTP {}", res.http_code);
                    let _ = fs::remove_file(&tmp_path);
                    if attempt < max_attempts {
                        thread::sleep(Duration::from_secs(attempt as u64));
                        continue;
                    }
                    return Ok(res);
                }
                if res.http_code >= 200 && res.http_code < 300 {
                    if dest.exists() {
                        let _ = fs::remove_file(dest);
                    }
                    fs::rename(&tmp_path, dest)
                        .map_err(|e| format!("error renombrando .dl: {}", e))?;
                    return Ok(res);
                } else {
                    let _ = fs::remove_file(&tmp_path);
                    return Ok(res);
                }
            }
            Err(err) => {
                let _ = fs::remove_file(&tmp_path);
                last_err = err;
                if attempt < max_attempts {
                    thread::sleep(Duration::from_secs(attempt as u64));
                }
            }
        }
    }

    Err(last_err)
}

fn run_curl(url: &str, out_path: &Path) -> Result<FetchResult, String> {
    let output = Command::new("curl")
        .arg("-sS")
        .arg("-L")
        .arg("--compressed")
        .arg("--connect-timeout")
        .arg("15")
        .arg("--max-time")
        .arg("600")
        .arg("-A")
        .arg(USER_AGENT)
        .arg("-H")
        .arg("Accept: */*")
        .arg("-H")
        .arg("Accept-Language: en-US,en;q=0.9")
        .arg("-H")
        .arg(format!("Referer: {}", REFERER))
        .arg("-w")
        .arg("\n%{http_code}\t%{content_type}")
        .arg("-o")
        .arg(out_path)
        .arg(url)
        .output()
        .map_err(|e| format!("curl exec error: {}", e))?;

    if !output.status.success() {
        let code = output.status.code().unwrap_or(-1);
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(format!("curl exit {}: {}", code, stderr.trim()));
    }

    let stdout = String::from_utf8_lossy(&output.stdout);
    let last_line = stdout.lines().last().unwrap_or("");
    let parts: Vec<&str> = last_line.split('\t').collect();
    let http_code = parts
        .first()
        .and_then(|s| s.trim().parse::<u16>().ok())
        .unwrap_or(0);
    let content_type = parts
        .get(1)
        .map(|s| s.trim().to_ascii_lowercase())
        .unwrap_or_default();

    Ok(FetchResult {
        http_code,
        content_type,
    })
}

fn encode_rel_path(path: &str) -> String {
    path.split('/')
        .map(encode_uri_component)
        .collect::<Vec<String>>()
        .join("/")
}

fn encode_uri_component(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || b == b'-' || b == b'_' || b == b'.' || b == b'~' {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{:02X}", b));
        }
    }
    out
}

fn format_bytes(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = KB * 1024.0;
    const GB: f64 = MB * 1024.0;
    let b = bytes as f64;
    if b >= GB {
        format!("{:.2} GB", b / GB)
    } else if b >= MB {
        format!("{:.2} MB", b / MB)
    } else if b >= KB {
        format!("{:.1} KB", b / KB)
    } else {
        format!("{} B", bytes)
    }
}
