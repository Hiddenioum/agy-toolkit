use super::{emit_progress, hex_lower};
use crate::discovery::Target;
use crate::net;
use reqwest::blocking::Client;
use reqwest::header::{ACCEPT_RANGES, CONTENT_RANGE, ETAG, IF_RANGE, LAST_MODIFIED, LOCATION, RANGE};
use reqwest::StatusCode;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256, Sha512};
use std::collections::VecDeque;
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc, Mutex,
};
use std::thread;
use std::time::{Duration, Instant};
use tauri::Manager;
use url::Url;

const MIN_PARALLEL_TOTAL: u64 = 4 * 1024 * 1024;
const MIN_SPLIT_REMAINING: u64 = 4 * 1024 * 1024;
const RANGE_WINDOW_BYTES: u64 = 2 * 1024 * 1024;
const MAX_PARALLEL_WORKERS: usize = 6;
const MAX_RETRY_ROUNDS: usize = 24;
const CHUNK_BUF_SIZE: usize = 64 * 1024;

#[derive(Clone, Serialize, Deserialize)]
struct SegmentRecord {
    start: u64,
    pos: u64,
    end: u64,
}

#[derive(Clone, Serialize, Deserialize)]
struct DownloadMeta {
    initial_url: String,
    etag: Option<String>,
    last_modified: Option<String>,
    total_bytes: u64,
    segments: Vec<SegmentRecord>,
}

struct LiveSegment {
    start: u64,
    pos: u64,
    end: u64,
    busy: bool,
}

struct Coordinator {
    meta_path: PathBuf,
    initial_url: String,
    etag: Option<String>,
    last_modified: Option<String>,
    total_bytes: u64,
    segments: Vec<LiveSegment>,
    speed_window: VecDeque<(Instant, u64)>,
    last_emit: Instant,
    last_meta_save: Instant,
    last_pct: Option<u8>,
    fatal_error: Option<String>,
}

impl Coordinator {
    fn downloaded_bytes(&self) -> u64 {
        self.segments
            .iter()
            .map(|s| s.pos.saturating_sub(s.start))
            .sum::<u64>()
            .min(self.total_bytes)
    }

    fn all_complete(&self) -> bool {
        self.segments.iter().all(|s| s.pos >= s.end)
    }

    fn record_bytes(&mut self, delta: u64, now: Instant) -> (u64, Option<u64>, bool) {
        self.speed_window.push_back((now, delta));
        let cutoff = now.checked_sub(Duration::from_millis(2200)).unwrap_or(now);
        while self
            .speed_window
            .front()
            .is_some_and(|&(ts, _)| ts < cutoff)
        {
            self.speed_window.pop_front();
        }

        let speed = if let Some(&(oldest, _)) = self.speed_window.front() {
            let elapsed = now.duration_since(oldest).as_secs_f64();
            if elapsed >= 0.25 {
                let sum: u64 = self.speed_window.iter().map(|&(_, b)| b).sum();
                Some((sum as f64 / elapsed) as u64)
            } else {
                None
            }
        } else {
            None
        };

        let downloaded = self.downloaded_bytes();
        let pct = ((downloaded.saturating_mul(100)) / self.total_bytes.max(1)).min(100) as u8;
        let should_emit = now.duration_since(self.last_emit) >= Duration::from_millis(90)
            || self.last_pct != Some(pct);
        if should_emit {
            self.last_emit = now;
            self.last_pct = Some(pct);
        }

        if now.duration_since(self.last_meta_save) >= Duration::from_millis(900) {
            self.save_meta();
            self.last_meta_save = now;
        }

        (downloaded, speed, should_emit)
    }

    fn save_meta(&self) {
        let doc = DownloadMeta {
            initial_url: self.initial_url.clone(),
            etag: self.etag.clone(),
            last_modified: self.last_modified.clone(),
            total_bytes: self.total_bytes,
            segments: self
                .segments
                .iter()
                .map(|s| SegmentRecord {
                    start: s.start,
                    pos: s.pos.min(s.end),
                    end: s.end,
                })
                .collect(),
        };
        if let Ok(bytes) = serde_json::to_vec(&doc) {
            let tmp = self.meta_path.with_extension("meta.tmp");
            if fs::write(&tmp, bytes).is_ok() {
                let _ = fs::rename(&tmp, &self.meta_path);
            }
        }
    }

    /// Acquires either an unowned incomplete segment OR dynamically splits the largest busy segment (work-stealing).
    fn acquire_segment(&mut self) -> Option<(usize, u64, u64)> {
        if self.fatal_error.is_some() {
            return None;
        }
        // 1. Prefer any unowned incomplete segment
        for (idx, seg) in self.segments.iter_mut().enumerate() {
            if !seg.busy && seg.pos < seg.end {
                seg.busy = true;
                return Some((idx, seg.pos, seg.end));
            }
        }

        // 2. Work-stealing: split the largest busy segment if remaining >= MIN_SPLIT_REMAINING
        let mut best: Option<(usize, u64)> = None;
        for (idx, seg) in self.segments.iter().enumerate() {
            let rem = seg.end.saturating_sub(seg.pos);
            if seg.busy && rem >= MIN_SPLIT_REMAINING {
                if best.is_none_or(|(_, best_rem)| rem > best_rem) {
                    best = Some((idx, rem));
                }
            }
        }

        if let Some((victim_idx, rem)) = best {
            let victim = &mut self.segments[victim_idx];
            let mid = victim.pos + (rem / 2);
            let stolen_end = victim.end;
            if mid < stolen_end {
                victim.end = mid;
                let new_idx = self.segments.len();
                self.segments.push(LiveSegment {
                    start: mid,
                    pos: mid,
                    end: stolen_end,
                    busy: true,
                });
                self.save_meta();
                return Some((new_idx, mid, stolen_end));
            }
        }

        None
    }
}

struct ProbeInfo {
    client: Client,
    resolved_url: Url,
    total_bytes: Option<u64>,
    supports_ranges: bool,
    etag: Option<String>,
    last_modified: Option<String>,
}

fn candidate_proxy_routes() -> Vec<Option<String>> {
    let mut routes: Vec<Option<String>> = Vec::new();
    if let Some(sys) = net::system_proxy_url() {
        routes.push(Some(sys));
    }
    routes.push(None);
    routes
}

fn build_transfer_client(proxy_url: Option<&str>, req_timeout_secs: u64) -> Result<Client, String> {
    let mut builder = Client::builder()
        .connect_timeout(Duration::from_secs(8))
        .timeout(Duration::from_secs(req_timeout_secs))
        .tcp_keepalive(Duration::from_secs(10))
        .pool_max_idle_per_host(MAX_PARALLEL_WORKERS + 2)
        .redirect(reqwest::redirect::Policy::none())
        .no_proxy();
    if let Some(proxy) = proxy_url {
        let p = reqwest::Proxy::all(proxy).map_err(|_| "Invalid proxy URL".to_owned())?;
        builder = builder.proxy(p);
    }
    builder
        .build()
        .map_err(|e| format!("Could not initialize transfer client: {e}"))
}

fn resolve_and_probe(
    initial_url: &Url,
    max_bytes: u64,
    allow_url: &dyn Fn(&Url) -> bool,
) -> Result<ProbeInfo, String> {
    let mut last_err = String::from("Could not reach release server.");

    for route in candidate_proxy_routes() {
        let Ok(client) = build_transfer_client(route.as_deref(), 25) else {
            continue;
        };
        match probe_with_client(&client, initial_url, max_bytes, allow_url) {
            Ok(info) => return Ok(info),
            Err(err) => last_err = err,
        }
    }

    Err(last_err)
}

fn probe_with_client(
    client: &Client,
    initial_url: &Url,
    max_bytes: u64,
    allow_url: &dyn Fn(&Url) -> bool,
) -> Result<ProbeInfo, String> {
    let mut url = initial_url.clone();
    for _ in 0..5 {
        if !allow_url(&url) {
            return Err("Refused to download from an untrusted host.".into());
        }
        let resp = client
            .get(url.clone())
            .header(RANGE, "bytes=0-0")
            .send()
            .map_err(|e| format!("Connection error: {e}"))?;

        if resp.status().is_redirection() {
            let loc = resp
                .headers()
                .get(LOCATION)
                .and_then(|h| h.to_str().ok())
                .ok_or("Redirect missing Location header.")?;
            url = url.join(loc).map_err(|_| "Invalid redirect URL.")?;
            continue;
        }

        let status = resp.status();
        let headers = resp.headers().clone();
        let etag = headers
            .get(ETAG)
            .and_then(|v| v.to_str().ok())
            .map(str::to_owned);
        let last_modified = headers
            .get(LAST_MODIFIED)
            .and_then(|v| v.to_str().ok())
            .map(str::to_owned);

        if status == StatusCode::PARTIAL_CONTENT {
            let total = headers
                .get(CONTENT_RANGE)
                .and_then(|v| v.to_str().ok())
                .and_then(parse_content_range_total)
                .ok_or("Server returned 206 without a valid Content-Range total.")?;
            if total == 0 || total > max_bytes {
                return Err("Download package reported an unexpected file size.".into());
            }
            return Ok(ProbeInfo {
                client: client.clone(),
                resolved_url: url,
                total_bytes: Some(total),
                supports_ranges: true,
                etag,
                last_modified,
            });
        }

        if status == StatusCode::OK {
            let total = resp.content_length();
            if total.is_some_and(|len| len == 0 || len > max_bytes) {
                return Err("Download package reported an unexpected file size.".into());
            }
            let accepts = headers
                .get(ACCEPT_RANGES)
                .and_then(|v| v.to_str().ok())
                .is_some_and(|v| v.eq_ignore_ascii_case("bytes"));
            return Ok(ProbeInfo {
                client: client.clone(),
                resolved_url: url,
                total_bytes: total,
                supports_ranges: accepts && total.is_some(),
                etag,
                last_modified,
            });
        }

        return Err(format!("Download server returned HTTP {status}."));
    }
    Err("Too many redirects while resolving download URL.".into())
}

fn parse_content_range_total(header_val: &str) -> Option<u64> {
    let (_, total_str) = header_val.trim().rsplit_once('/')?;
    total_str.trim().parse::<u64>().ok()
}

fn write_at_offset(file: &File, mut buf: &[u8], mut offset: u64) -> Result<(), String> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::FileExt;
        file.write_all_at(buf, offset)
            .map_err(|e| format!("Disk write error: {e}"))?;
        let _ = &mut buf;
        let _ = &mut offset;
        Ok(())
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::FileExt;
        while !buf.is_empty() {
            let written = file
                .seek_write(buf, offset)
                .map_err(|e| format!("Disk write error: {e}"))?;
            if written == 0 {
                return Err("Disk write returned 0 bytes.".into());
            }
            buf = &buf[written..];
            offset += written as u64;
        }
        Ok(())
    }
}

fn initial_segments(total_bytes: u64) -> Vec<LiveSegment> {
    let count = if total_bytes < MIN_PARALLEL_TOTAL {
        1
    } else if total_bytes < 24 * 1024 * 1024 {
        3
    } else {
        MAX_PARALLEL_WORKERS
    };
    let chunk = total_bytes / (count as u64);
    let mut out = Vec::with_capacity(count);
    for i in 0..count {
        let start = (i as u64) * chunk;
        let end = if i + 1 == count {
            total_bytes
        } else {
            (i as u64 + 1) * chunk
        };
        out.push(LiveSegment {
            start,
            pos: start,
            end,
            busy: false,
        });
    }
    out
}

fn cache_paths(app: &tauri::AppHandle, initial_url: &Url) -> Option<(PathBuf, PathBuf)> {
    let base = app.path().app_cache_dir().ok()?.join("downloads");
    fs::create_dir_all(&base).ok()?;
    let digest = Sha256::digest(initial_url.as_str().as_bytes());
    let key = &hex_lower(&digest)[..20];
    Some((
        base.join(format!("pkg-{key}.part")),
        base.join(format!("pkg-{key}.meta.json")),
    ))
}

fn try_load_resumable(
    part_path: &Path,
    meta_path: &Path,
    initial_url: &Url,
    probe: &ProbeInfo,
    total_bytes: u64,
) -> Option<Vec<LiveSegment>> {
    let meta_bytes = fs::read(meta_path).ok()?;
    let saved: DownloadMeta = serde_json::from_slice(&meta_bytes).ok()?;
    let part_len = fs::metadata(part_path).ok()?.len();
    if part_len != total_bytes
        || saved.total_bytes != total_bytes
        || saved.initial_url != initial_url.as_str()
    {
        return None;
    }
    if let (Some(ref saved_etag), Some(ref curr_etag)) = (&saved.etag, &probe.etag) {
        if saved_etag != curr_etag {
            return None;
        }
    }
    if saved.segments.is_empty() {
        return None;
    }
    let mut cursor = 0u64;
    let mut live = Vec::with_capacity(saved.segments.len());
    for seg in saved.segments {
        if seg.start != cursor || seg.pos < seg.start || seg.pos > seg.end {
            return None;
        }
        cursor = seg.end;
        live.push(LiveSegment {
            start: seg.start,
            pos: seg.pos,
            end: seg.end,
            busy: false,
        });
    }
    if cursor != total_bytes {
        return None;
    }
    Some(live)
}

pub fn download_resilient(
    app: &tauri::AppHandle,
    target: Target,
    initial_url: &Url,
    dest: &Path,
    max_bytes: u64,
    allow_url: impl Fn(&Url) -> bool + Sync,
) -> Result<String, String> {
    emit_progress(
        app,
        target,
        "Connecting to release server…",
        Some(0),
        None,
        None,
        None,
    );

    let probe = resolve_and_probe(initial_url, max_bytes, &allow_url)?;

    if !probe.supports_ranges || probe.total_bytes.is_none() {
        return download_single_stream_fallback(
            app,
            target,
            initial_url,
            dest,
            max_bytes,
            &allow_url,
        );
    }

    let total_bytes = probe.total_bytes.unwrap();
    let (part_path, meta_path) = match cache_paths(app, initial_url) {
        Some(paths) => paths,
        None => (
            dest.with_extension("agy.part"),
            dest.with_extension("agy.meta.json"),
        ),
    };

    let resumed_segments = try_load_resumable(&part_path, &meta_path, initial_url, &probe, total_bytes);
    let part_file = if resumed_segments.is_some() {
        OpenOptions::new()
            .read(true)
            .write(true)
            .open(&part_path)
            .map_err(|e| format!("Could not open partial download file: {e}"))?
    } else {
        let f = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(true)
            .open(&part_path)
            .map_err(|e| format!("Could not allocate download file: {e}"))?;
        f.set_len(total_bytes)
            .map_err(|e| format!("Insufficient disk space or allocation error: {e}"))?;
        f
    };

    let segments = resumed_segments.unwrap_or_else(|| initial_segments(total_bytes));
    let worker_count = if total_bytes < MIN_PARALLEL_TOTAL {
        1
    } else if total_bytes < 24 * 1024 * 1024 {
        3
    } else {
        MAX_PARALLEL_WORKERS
    };

    let shared_file = Arc::new(part_file);
    let shared_state = Arc::new(Mutex::new(Coordinator {
        meta_path: meta_path.clone(),
        initial_url: initial_url.to_string(),
        etag: probe.etag.clone(),
        last_modified: probe.last_modified.clone(),
        total_bytes,
        segments,
        speed_window: VecDeque::new(),
        last_emit: Instant::now() - Duration::from_secs(1),
        last_meta_save: Instant::now(),
        last_pct: None,
        fatal_error: None,
    }));

    {
        let coord = shared_state.lock().unwrap();
        coord.save_meta();
        let already = coord.downloaded_bytes();
        if already > 0 {
            let pct = ((already.saturating_mul(100)) / total_bytes.max(1)).min(100) as u8;
            emit_progress(
                app,
                target,
                "Resuming download…",
                Some(pct),
                Some(already),
                Some(total_bytes),
                None,
            );
        }
    }

    let bridge_lock = Arc::new(Mutex::new((
        probe.client.clone(),
        probe.resolved_url.clone(),
        Instant::now(),
    )));
    let cancelled = Arc::new(AtomicBool::new(false));

    thread::scope(|scope| {
        for _ in 0..worker_count {
            let state = Arc::clone(&shared_state);
            let file = Arc::clone(&shared_file);
            let bridge = Arc::clone(&bridge_lock);
            let cancel_flag = Arc::clone(&cancelled);
            let allow_ref = &allow_url;

            scope.spawn(move || {
                let mut buf = vec![0u8; CHUNK_BUF_SIZE];

                loop {
                    if cancel_flag.load(Ordering::Relaxed) {
                        break;
                    }
                    let Some((seg_idx, mut pos, mut current_end)) = ({
                        let mut guard = state.lock().unwrap();
                        guard.acquire_segment()
                    }) else {
                        break;
                    };

                    let mut retry_round = 0usize;
                    while pos < current_end && !cancel_flag.load(Ordering::Relaxed) {
                        current_end = state.lock().unwrap().segments[seg_idx].end;
                        if pos >= current_end {
                            break;
                        }
                        let window_end = (pos + RANGE_WINDOW_BYTES).min(current_end);

                        let (client, active_url) = {
                            let b = bridge.lock().unwrap();
                            (b.0.clone(), b.1.clone())
                        };

                        let mut req = client
                            .get(active_url)
                            .header(RANGE, format!("bytes={pos}-{}", window_end - 1));
                        if let Some(etag) = state
                            .lock()
                            .unwrap()
                            .etag
                            .as_deref()
                            .filter(|t| !t.starts_with("W/"))
                        {
                            req = req.header(IF_RANGE, etag);
                        }

                        let stream_result = (|| -> Result<(), String> {
                            let mut resp = req
                                .send()
                                .map_err(|e| format!("Network request error: {e}"))?;
                            if resp.status() != StatusCode::PARTIAL_CONTENT {
                                return Err(format!(
                                    "Unexpected HTTP status {} on range request",
                                    resp.status()
                                ));
                            }

                            loop {
                                if cancel_flag.load(Ordering::Relaxed) {
                                    return Ok(());
                                }
                                current_end = state.lock().unwrap().segments[seg_idx].end;
                                let target_end = window_end.min(current_end);
                                if pos >= target_end {
                                    return Ok(());
                                }

                                let max_to_read =
                                    ((target_end - pos) as usize).min(buf.len());
                                let n = resp
                                    .read(&mut buf[..max_to_read])
                                    .map_err(|e| format!("Stream interrupted: {e}"))?;
                                if n == 0 {
                                    if pos < target_end {
                                        return Err("Connection closed prematurely.".into());
                                    }
                                    return Ok(());
                                }

                                write_at_offset(&file, &buf[..n], pos)?;
                                pos += n as u64;
                                retry_round = 0;

                                let now = Instant::now();
                                let mut emit_snapshot = None;
                                {
                                    let mut guard = state.lock().unwrap();
                                    guard.segments[seg_idx].pos = pos;
                                    current_end = guard.segments[seg_idx].end;
                                    let (dl, speed, should_emit) =
                                        guard.record_bytes(n as u64, now);
                                    if should_emit {
                                        let pct = ((dl.saturating_mul(100))
                                            / guard.total_bytes.max(1))
                                            .min(100) as u8;
                                        emit_snapshot = Some((pct, dl, guard.total_bytes, speed));
                                    }
                                }

                                if let Some((pct, dl, tot, speed)) = emit_snapshot {
                                    emit_progress(
                                        app,
                                        target,
                                        "Downloading package…",
                                        Some(pct),
                                        Some(dl),
                                        Some(tot),
                                        speed,
                                    );
                                }
                            }
                        })();

                        match stream_result {
                            Ok(()) => continue,
                            Err(err) => {
                                retry_round += 1;
                                {
                                    let mut guard = state.lock().unwrap();
                                    guard.segments[seg_idx].pos = pos;
                                    guard.save_meta();
                                    if retry_round > MAX_RETRY_ROUNDS {
                                        guard.segments[seg_idx].busy = false;
                                        guard.fatal_error = Some(format!(
                                            "Download interrupted after {MAX_RETRY_ROUNDS} reconnect attempts ({err}). Progress was saved and will resume next time."
                                        ));
                                        cancel_flag.store(true, Ordering::Relaxed);
                                        break;
                                    }
                                    let dl = guard.downloaded_bytes();
                                    let pct = ((dl.saturating_mul(100))
                                        / guard.total_bytes.max(1))
                                        .min(100) as u8;
                                    emit_progress(
                                        app,
                                        target,
                                        format!(
                                            "Connection interrupted — rebuilding bridge (retry {retry_round})…"
                                        ),
                                        Some(pct),
                                        Some(dl),
                                        Some(guard.total_bytes),
                                        None,
                                    );
                                }

                                let wait_ms = match retry_round {
                                    1 => 800,
                                    2 => 1500,
                                    3 => 2500,
                                    _ => 4000,
                                };
                                thread::sleep(Duration::from_millis(wait_ms));

                                // Rebuild bridge if not already refreshed in the last 1.2s by another worker
                                let should_refresh = {
                                    let b = bridge.lock().unwrap();
                                    b.2.elapsed() >= Duration::from_millis(1200)
                                };
                                if should_refresh {
                                    if let Ok(fresh) = resolve_and_probe(
                                        initial_url,
                                        max_bytes,
                                        allow_ref,
                                    ) {
                                        if fresh.total_bytes == Some(total_bytes) {
                                            let mut b = bridge.lock().unwrap();
                                            *b = (fresh.client, fresh.resolved_url, Instant::now());
                                        }
                                    }
                                }
                            }
                        }
                    }

                    let mut guard = state.lock().unwrap();
                    guard.segments[seg_idx].busy = false;
                    guard.save_meta();
                }
            });
        }
    });

    {
        let guard = shared_state.lock().unwrap();
        if let Some(ref fatal) = guard.fatal_error {
            return Err(fatal.clone());
        }
        if !guard.all_complete() {
            return Err("Download did not complete all segments.".into());
        }
    }

    shared_file
        .sync_data()
        .map_err(|e| format!("Could not flush downloaded file: {e}"))?;
    drop(shared_file);

    emit_progress(
        app,
        target,
        "Verifying package integrity…",
        Some(100),
        Some(total_bytes),
        Some(total_bytes),
        None,
    );

    let sha512 = hash_and_finalize_file(&part_path, dest)?;
    let _ = fs::remove_file(&meta_path);
    let _ = fs::remove_file(&part_path);

    Ok(sha512)
}

fn hash_and_finalize_file(part_path: &Path, dest: &Path) -> Result<String, String> {
    let mut src = File::open(part_path).map_err(|e| e.to_string())?;
    src.seek(SeekFrom::Start(0)).map_err(|e| e.to_string())?;
    let mut hasher = Sha512::new();
    let mut buf = vec![0u8; 128 * 1024];

    if fs::rename(part_path, dest).is_ok() {
        let mut moved = File::open(dest).map_err(|e| e.to_string())?;
        loop {
            let n = moved.read(&mut buf).map_err(|e| e.to_string())?;
            if n == 0 {
                break;
            }
            hasher.update(&buf[..n]);
        }
        return Ok(hex_lower(&hasher.finalize()));
    }

    let mut out = File::create(dest).map_err(|e| e.to_string())?;
    loop {
        let n = src.read(&mut buf).map_err(|e| e.to_string())?;
        if n == 0 {
            break;
        }
        out.write_all(&buf[..n]).map_err(|e| e.to_string())?;
        hasher.update(&buf[..n]);
    }
    out.flush().map_err(|e| e.to_string())?;
    Ok(hex_lower(&hasher.finalize()))
}

fn download_single_stream_fallback(
    app: &tauri::AppHandle,
    target: Target,
    initial_url: &Url,
    dest: &Path,
    max_bytes: u64,
    allow_url: &dyn Fn(&Url) -> bool,
) -> Result<String, String> {
    let mut last_err = String::from("Download failed.");
    for attempt in 1..=6 {
        let probe = match resolve_and_probe(initial_url, max_bytes, allow_url) {
            Ok(p) => p,
            Err(e) => {
                last_err = e;
                thread::sleep(Duration::from_millis(1200 * attempt));
                continue;
            }
        };
        let res = (|| -> Result<String, String> {
            let mut resp = probe
                .client
                .get(probe.resolved_url)
                .send()
                .and_then(reqwest::blocking::Response::error_for_status)
                .map_err(|e| e.to_string())?;
            let total = resp.content_length();
            let mut file = File::create(dest).map_err(|e| e.to_string())?;
            let mut hasher = Sha512::new();
            let mut buf = vec![0u8; CHUNK_BUF_SIZE];
            let mut downloaded = 0u64;
            let mut last_emit = Instant::now() - Duration::from_secs(1);

            loop {
                let n = resp.read(&mut buf).map_err(|e| e.to_string())?;
                if n == 0 {
                    break;
                }
                downloaded = downloaded.saturating_add(n as u64);
                if downloaded > max_bytes {
                    return Err("Downloaded package exceeded size limit.".into());
                }
                file.write_all(&buf[..n]).map_err(|e| e.to_string())?;
                hasher.update(&buf[..n]);
                if last_emit.elapsed() >= Duration::from_millis(90) {
                    let pct = total
                        .map(|t| ((downloaded.saturating_mul(100)) / t.max(1)).min(100) as u8);
                    emit_progress(
                        app,
                        target,
                        "Downloading package…",
                        pct,
                        Some(downloaded),
                        total,
                        None,
                    );
                    last_emit = Instant::now();
                }
            }
            file.flush().map_err(|e| e.to_string())?;
            if downloaded == 0 || total.is_some_and(|t| t != downloaded) {
                return Err("Incomplete stream.".into());
            }
            Ok(hex_lower(&hasher.finalize()))
        })();

        match res {
            Ok(hash) => return Ok(hash),
            Err(e) => {
                last_err = e;
                emit_progress(
                    app,
                    target,
                    format!("Connection interrupted — retrying ({attempt}/6)…"),
                    None,
                    None,
                    None,
                    None,
                );
                thread::sleep(Duration::from_millis(1200 * attempt));
            }
        }
    }
    Err(last_err)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_and_steals_largest_busy_segment_cleanly() {
        let dir = tempfile::tempdir().unwrap();
        let total = 30 * 1024 * 1024;
        let mut coord = Coordinator {
            meta_path: dir.path().join("test.meta.json"),
            initial_url: "https://storage.googleapis.com/test.tar.gz".into(),
            etag: Some("\"v1\"".into()),
            last_modified: None,
            total_bytes: total,
            segments: vec![LiveSegment {
                start: 0,
                pos: 2 * 1024 * 1024,
                end: total,
                busy: true,
            }],
            speed_window: VecDeque::new(),
            last_emit: Instant::now(),
            last_meta_save: Instant::now(),
            last_pct: None,
            fatal_error: None,
        };

        let stolen = coord.acquire_segment().unwrap();
        assert_eq!(stolen.0, 1);
        assert_eq!(coord.segments.len(), 2);
        assert_eq!(coord.segments[0].end, stolen.1);
        assert_eq!(stolen.2, total);
    }

    #[test]
    fn parses_content_range_totals() {
        assert_eq!(
            parse_content_range_total("bytes 0-0/212002264"),
            Some(212_002_264)
        );
        assert_eq!(parse_content_range_total("bytes 0-10/*"), None);
    }
}
