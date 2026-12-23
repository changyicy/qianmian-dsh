//! Official DSH download channel.
//!
//! The public desktop download endpoint always redirects to the current signed Windows x64
//! installer. We discover its real file name and size from that response, and never accept a
//! renderer-supplied URL or version. Transfers are restartable byte ranges written privately
//! and published into the project-owned downloads folder only after a local SHA-256 receipt.

use crate::models::{DownloadTask, ReleaseInfo};
use crate::state::{data_root, ensure_layout, AppState, DownloadControl};
use crate::util::{atomic_write, new_id, now_iso, tail_log};
use reqwest::header::{CONTENT_DISPOSITION, CONTENT_RANGE, CONTENT_LENGTH, LAST_MODIFIED, RANGE};
use reqwest::StatusCode;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
#[cfg(windows)]
use std::os::windows::process::CommandExt;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

const OFFICIAL_LATEST_URL: &str = "https://download.deepseek.com/desktop/dsh-latest-windows-x64.exe";
const CHUNK_BYTES: u64 = 512 * 1024;
const READ_BUFFER_BYTES: usize = 64 * 1024;
const MAX_CONSECUTIVE_FAILURES: u32 = 5;
// Official 7-Zip Extra 26.06 console extractor. It is embedded so installing an instance only
// unpacks the verified official payload into a private directory: no installer UI, shortcuts,
// registry entries, or changes to an existing DSH installation.
const BUNDLED_EXTRACTOR: &[u8] = include_bytes!("../resources/7za.exe");
const BUNDLED_EXTRACTOR_SHA256: &str = "5f891b035cc23fa7923c135cf22b6d97464c61858a96a374b9ce365ed2ffb566";

#[derive(Clone, Debug)]
struct LatestAsset {
    version: String,
    url: String,
    file_name: String,
    size: u64,
    release_date: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Receipt {
    version: String,
    file_name: String,
    size: u64,
    sha256: String,
    verified_at: String,
    source_url: String,
}

fn probe_client() -> Result<reqwest::blocking::Client, String> {
    reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(30))
        .connect_timeout(Duration::from_secs(12))
        .user_agent(concat!("Qianmian-DSH/", env!("CARGO_PKG_VERSION")))
        .build()
        .map_err(|e| format!("无法初始化官网连接：{e}"))
}

fn transfer_client() -> Result<reqwest::blocking::Client, String> {
    reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(30))
        .connect_timeout(Duration::from_secs(12))
        // Each request transfers one bounded range. If a connection stalls or drops, the range is
        // retried from the last written byte. Pause/cancel flags are checked around every read.
        .user_agent(concat!("Qianmian-DSH/", env!("CARGO_PKG_VERSION")))
        .build()
        .map_err(|e| format!("无法初始化下载连接：{e}"))
}

/// Unit tests use this override to exercise range/retry/pause logic against a local server.
#[cfg(test)]
static TEST_SOURCE_URL: std::sync::OnceLock<std::sync::Mutex<Option<String>>> = std::sync::OnceLock::new();

fn official_url() -> String {
    #[cfg(test)]
    if let Some(url) = TEST_SOURCE_URL.get().and_then(|m| m.lock().ok()).and_then(|g| g.clone()) {
        return url;
    }
    OFFICIAL_LATEST_URL.to_string()
}

fn valid_release_version(v: &str) -> bool {
    if v.is_empty()
        || v.len() > 64
        || !v.starts_with(|c: char| c.is_ascii_digit())
        || !v.chars().all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-')
        || v.contains("..")
    {
        return false;
    }
    let mut parts = v.splitn(2, '-');
    let core = parts.next().unwrap_or_default();
    let numbers: Vec<&str> = core.split('.').collect();
    let valid_core = numbers.len() == 3
        && numbers.iter().all(|n| {
            !n.is_empty()
                && n.chars().all(|c| c.is_ascii_digit())
                && (n.len() == 1 || !n.starts_with('0'))
                && n.parse::<u64>().is_ok()
        });
    let valid_suffix = match parts.next() {
        None => true,
        Some(suffix) => {
            !suffix.is_empty()
                && !suffix.starts_with('.')
                && !suffix.ends_with('.')
                && suffix.split('.').all(|part| !part.is_empty())
        }
    };
    valid_core && valid_suffix
}

fn safe_installer_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 180
        && !name.contains('/')
        && !name.contains('\\')
        && !name.contains(':')
        && !name.contains("..")
        && name.to_ascii_lowercase().ends_with(".exe")
        && !name.chars().any(|c| c.is_control() || (!c.is_ascii_alphanumeric() && !"._-+ ()".contains(c)))
}

fn parse_disposition_filename(value: &str) -> Option<String> {
    let lower = value.to_ascii_lowercase();
    let at = lower.find("filename=")?;
    let rest = value[at + "filename=".len()..].trim_start();
    let name = if let Some(quoted) = rest.strip_prefix('"') {
        quoted.split('"').next()?
    } else {
        rest.split(';').next()?.trim()
    };
    let name = name.trim();
    if !safe_installer_name(name) {
        return None;
    }
    Some(name.to_string())
}

/// `deepseek-harness-0.3.0-rc.4-win-x64.exe` -> `0.3.0-rc.4`.
fn version_from_file_name(name: &str) -> Option<String> {
    let lower = name.to_ascii_lowercase();
    let start = lower.strip_prefix("deepseek-harness-").map(|_| "deepseek-harness-".len())?;
    let rest = &name[start..];
    let rest_lower = rest.to_ascii_lowercase();
    let end = rest_lower.find("-win-")?;
    let version = &rest[..end];
    if valid_release_version(version) && version.len() <= 48 {
        Some(version.to_string())
    } else {
        None
    }
}

fn parse_content_range(value: &str) -> Option<(u64, u64, u64)> {
    // bytes 0-0/312770288 (an unknown total `*` is deliberately rejected).
    let (span, total) = value.trim().strip_prefix("bytes ")?.split_once('/')?;
    let (a, b) = span.split_once('-')?;
    let start = a.trim().parse::<u64>().ok()?;
    let end = b.trim().parse::<u64>().ok()?;
    let total = total.trim().parse::<u64>().ok()?;
    if start > end || end >= total || total == 0 { return None; }
    Some((start, end, total))
}

fn normalized_http_date(raw: &str) -> String {
    chrono::DateTime::parse_from_rfc2822(raw)
        .map(|d| d.with_timezone(&chrono::Utc).to_rfc3339_opts(chrono::SecondsFormat::Secs, true))
        .unwrap_or_else(|_| raw.trim().to_string())
}

fn probe_latest_asset() -> Result<LatestAsset, String> {
    let url = official_url();
    let response = probe_client()?
        .get(&url)
        .header(RANGE, "bytes=0-0")
        .send()
        .map_err(|e| format!("无法连接 DeepSeek 官网下载服务：{e}"))?;
    let status = response.status();
    if !status.is_success() {
        return Err(format!("DeepSeek 官网下载服务返回 HTTP {}，暂时无法获取最新版信息。", status.as_u16()));
    }
    let headers = response.headers().clone();
    drop(response);
    let disposition = headers.get(CONTENT_DISPOSITION).and_then(|v| v.to_str().ok()).ok_or("官网响应缺少安装包文件名，无法确认最新版本。")?;
    let file_name = parse_disposition_filename(disposition).ok_or("官网返回的安装包文件名不符合安全要求，已停止。")?;
    let version = version_from_file_name(&file_name).ok_or("无法从官网最新安装包名称识别版本号，官网格式可能已更新。")?;
    let (size, release_date) = if status == StatusCode::PARTIAL_CONTENT {
        let range = headers.get(CONTENT_RANGE).and_then(|v| v.to_str().ok()).ok_or("官网未返回完整的文件大小信息。")?;
        (parse_content_range(range).ok_or("官网返回的文件范围信息无效。")?.2,
         headers.get(LAST_MODIFIED).and_then(|v| v.to_str().ok()).map(normalized_http_date).unwrap_or_default())
    } else {
        (headers.get(CONTENT_LENGTH).and_then(|v| v.to_str().ok()).and_then(|v| v.trim().parse::<u64>().ok()).filter(|n| *n > 0).ok_or("官网未返回安装包大小。")?,
         headers.get(LAST_MODIFIED).and_then(|v| v.to_str().ok()).map(normalized_http_date).unwrap_or_default())
    };
    if size < 1024 * 1024 {
        return Err("官网返回的安装包体积异常，已停止获取。".into());
    }
    Ok(LatestAsset { version, url, file_name, size, release_date })
}

fn downloads_dir(state: &AppState) -> PathBuf { data_root(&state.config()).join("downloads") }

fn receipt_path(dir: &Path, version: &str) -> PathBuf {
    dir.join(format!(".official-{version}.verified.json"))
}

fn partial_path(dir: &Path, id: &str) -> PathBuf {
    dir.join(format!(".official-{id}.part"))
}

fn read_verified_receipt(dir: &Path, version: &str, file_name: &str, expected_size: u64) -> Option<Receipt> {
    if !valid_release_version(version) { return None; }
    let text = fs::read_to_string(receipt_path(dir, version)).ok()?;
    let receipt: Receipt = serde_json::from_str(&text).ok()?;
    if receipt.version != version || receipt.source_url != official_url() || receipt.file_name != file_name || !safe_installer_name(&receipt.file_name) || receipt.size != expected_size || receipt.sha256.len() != 64 || !receipt.sha256.chars().all(|c| c.is_ascii_hexdigit()) { return None; }
    let metadata = fs::metadata(dir.join(file_name)).ok()?;
    (metadata.is_file() && metadata.len() == expected_size).then_some(receipt)
}

/// Ask the official endpoint for its current Windows x64 release and combine that metadata with
/// our own verified-download receipt. No third-party release list or renderer URL is involved.
pub fn latest_release(state: &AppState) -> Result<ReleaseInfo, String> {
    let cfg = state.config();
    ensure_layout(&cfg)?;
    let dir = downloads_dir(state);
    let asset = probe_latest_asset()?;
    let receipt = read_verified_receipt(&dir, &asset.version, &asset.file_name, asset.size);
    let downloaded = receipt.is_some();
    Ok(ReleaseInfo {
        version: asset.version,
        tag: "official-latest".into(),
        url: asset.url,
        size: asset.size,
        sha256: receipt.map(|r| r.sha256).unwrap_or_default(),
        release_date: asset.release_date,
        channel: "official".into(),
        file_name: asset.file_name.clone(),
        downloaded,
        downloaded_path: if downloaded { dir.join(&asset.file_name).to_string_lossy().to_string() } else { String::new() },
    })
}

/// Read only installers completed by our official engine, each backed by a local receipt.
/// This is the source for the first (downloaded folder) option on the create page, including
/// still-valid older downloads after the website has moved on to a newer latest version.
pub fn downloaded_versions(state: &AppState) -> Result<Vec<ReleaseInfo>, String> {
    let cfg = state.config();
    ensure_layout(&cfg)?;
    let dir = downloads_dir(state);
    let mut result = Vec::new();
    for entry in fs::read_dir(&dir).map_err(|e| format!("无法读取千面下载文件夹：{e}"))?.flatten() {
        let name = entry.file_name().to_string_lossy().to_string();
        let Some(version) = name.strip_prefix(".official-").and_then(|s| s.strip_suffix(".verified.json")) else { continue; };
        if !valid_release_version(version) { continue; }
        let Ok(text) = fs::read_to_string(entry.path()) else { continue; };
        let Ok(receipt) = serde_json::from_str::<Receipt>(&text) else { continue; };
        if receipt.version != version || receipt.source_url != official_url() || !safe_installer_name(&receipt.file_name)
            || receipt.sha256.len() != 64 || !receipt.sha256.chars().all(|c| c.is_ascii_hexdigit())
            || fs::metadata(dir.join(&receipt.file_name)).map(|m| !m.is_file() || m.len() != receipt.size).unwrap_or(true)
        { continue; }
        result.push(ReleaseInfo {
            version: receipt.version.clone(), tag: "official-downloaded".into(), url: receipt.source_url.clone(), size: receipt.size,
            sha256: receipt.sha256.clone(), release_date: receipt.verified_at.clone(), channel: "official".into(),
            file_name: receipt.file_name.clone(), downloaded: true, downloaded_path: dir.join(&receipt.file_name).to_string_lossy().to_string(),
        });
    }
    result.sort_by(|a, b| b.release_date.cmp(&a.release_date));
    Ok(result)
}

pub fn sha256_file(path: &Path) -> Result<String, String> {
    let mut file = File::open(path).map_err(|e| format!("无法打开文件计算 SHA-256：{e}"))?;
    let mut hash = Sha256::new();
    let mut buf = [0u8; 256 * 1024];
    loop {
        let n = file.read(&mut buf).map_err(|e| format!("读取文件计算 SHA-256 失败：{e}"))?;
        if n == 0 { break; }
        hash.update(&buf[..n]);
    }
    Ok(hash.finalize().iter().map(|b| format!("{b:02x}")).collect())
}

pub fn list_downloads(state: &AppState) -> Vec<DownloadTask> {
    let mut list: Vec<DownloadTask> = state.tasks.lock().unwrap().values().cloned().collect();
    list.sort_by(|a, b| a.created_at.cmp(&b.created_at));
    list
}

enum WorkerEnd { Done, Paused, Canceled }

fn set_task(state: &AppState, id: &str, update: impl FnOnce(&mut DownloadTask)) {
    if let Some(task) = state.tasks.lock().unwrap().get_mut(id) { update(task); }
}

fn spawn_worker(state: AppState, id: String, asset: LatestAsset) {
    thread::spawn(move || {
        match download_worker(&state, &id, &asset) {
            Ok(WorkerEnd::Paused) => { /* task and control stay available for resume */ }
            Ok(WorkerEnd::Done) => { state.controls.lock().unwrap().remove(&id); }
            Ok(WorkerEnd::Canceled) => {
                let dir = downloads_dir(&state);
                let _ = fs::remove_file(partial_path(&dir, &id));
                state.tasks.lock().unwrap().remove(&id);
                state.controls.lock().unwrap().remove(&id);
            }
            Err(error) => {
                let dir = downloads_dir(&state);
                // A failed task is restarted as a fresh request. Never leave an unreferenced
                // partial file behind or present a partial file as an installer.
                let _ = fs::remove_file(partial_path(&dir, &id));
                set_task(&state, &id, |t| { t.status = "failed".into(); t.error = Some(error.clone()); t.speed = 0; });
                state.controls.lock().unwrap().remove(&id);
                tail_log(&data_root(&state.config()), "download", &format!("official {} failed: {error}", asset.version));
            }
        }
    });
}

fn start_new_task(state: &AppState, asset: &LatestAsset) -> DownloadTask {
    let dir = downloads_dir(state);
    let id = new_id();
    let final_path = dir.join(&asset.file_name);
    state.controls.lock().unwrap().insert(id.clone(), Arc::new(DownloadControl::default()));
    let task = DownloadTask {
        id: id.clone(),
        created_at: now_iso(),
        version: asset.version.clone(),
        url: asset.url.clone(),
        file_name: asset.file_name.clone(),
        saved_path: final_path.to_string_lossy().to_string(),
        status: "queued".into(),
        downloaded: 0,
        total: asset.size,
        speed: 0,
        error: None,
    };
    state.tasks.lock().unwrap().insert(id.clone(), task.clone());
    spawn_worker(state.clone(), id, asset.clone());
    task
}

fn active_status(status: &str) -> bool { matches!(status, "queued" | "downloading" | "paused" | "verifying") }

/// Begin downloading whatever the official endpoint currently serves. The request carries no
/// version/URL from the renderer. Only one active official task is kept; double clicks are idempotent.
pub fn start_latest_download(state: &AppState) -> Result<DownloadTask, String> {
    let cfg = state.config();
    ensure_layout(&cfg)?;
    if let Some(existing) = state.tasks.lock().unwrap().values().find(|t| active_status(&t.status)) { return Ok(existing.clone()); }
    let asset = probe_latest_asset()?;
    {
        let mut tasks = state.tasks.lock().unwrap();
        if let Some(existing) = tasks.values().find(|t| active_status(&t.status)) { return Ok(existing.clone()); }
        tasks.retain(|_, t| t.status != "failed");
        let dir = downloads_dir(state);
        if let Some(existing) = tasks.values().find(|t| t.version == asset.version && t.status == "downloaded" && read_verified_receipt(&dir, &asset.version, &asset.file_name, asset.size).is_some()) { return Ok(existing.clone()); }
    }
    let dir = downloads_dir(state);
    if read_verified_receipt(&dir, &asset.version, &asset.file_name, asset.size).is_some() {
        // Another path (for example the create-instance button) already completed this exact build.
        return Ok(DownloadTask { id: new_id(), created_at: now_iso(), version: asset.version.clone(), url: asset.url.clone(), file_name: asset.file_name.clone(), saved_path: dir.join(&asset.file_name).to_string_lossy().to_string(), status: "downloaded".into(), downloaded: asset.size, total: asset.size, speed: 0, error: None });
    }
    Ok(start_new_task(state, &asset))
}

fn pause_or_cancel(state: &AppState, id: &str, control: &DownloadControl, out: &mut File, downloaded: u64) -> Result<Option<WorkerEnd>, String> {
    if control.cancel.load(Ordering::Relaxed) {
        let _ = out.flush();
        return Ok(Some(WorkerEnd::Canceled));
    }
    if control.pause.load(Ordering::Relaxed) {
        out.flush().map_err(|e| format!("暂停时保存下载进度失败：{e}"))?;
        set_task(state, id, |t| { t.status = "paused".into(); t.downloaded = downloaded; t.speed = 0; t.error = None; });
        return Ok(Some(WorkerEnd::Paused));
    }
    Ok(None)
}

fn download_worker(state: &AppState, id: &str, asset: &LatestAsset) -> Result<WorkerEnd, String> {
    let dir = downloads_dir(state);
    let partial = partial_path(&dir, id);
    let final_path = dir.join(&asset.file_name);
    let control = state.controls.lock().unwrap().get(id).cloned().ok_or("下载任务的控制状态已丢失。")?;
    let mut out = OpenOptions::new().create(true).append(true).open(&partial).map_err(|e| format!("无法创建下载文件：{e}"))?;
    let mut downloaded = out.metadata().map_err(|e| e.to_string())?.len();
    if downloaded > asset.size {
        out.set_len(0).map_err(|e| e.to_string())?;
        downloaded = 0;
    }
    set_task(state, id, |t| { t.status = "downloading".into(); t.downloaded = downloaded; t.total = asset.size; t.speed = 0; t.error = None; t.saved_path = final_path.to_string_lossy().to_string(); });
    let client = transfer_client()?;
    let mut buffer = vec![0u8; READ_BUFFER_BYTES];
    let mut failures = 0u32;
    let mut last_error = String::new();
    let mut window_start = Instant::now();
    let mut window_bytes = 0u64;

    loop {
        if let Some(end) = pause_or_cancel(state, id, &control, &mut out, downloaded)? { return Ok(end); }
        if downloaded >= asset.size { break; }
        if failures >= MAX_CONSECUTIVE_FAILURES {
            return Err(format!("官网连接连续中断，已停止下载（{last_error}）。已下载的 {}，可稍后重试。", format_bytes(downloaded)));
        }
        let end = (downloaded + CHUNK_BYTES - 1).min(asset.size - 1);
        let before = downloaded;
        let request = client.get(&asset.url).header(RANGE, format!("bytes={downloaded}-{end}"));
        match request.send() {
            Ok(mut response) => {
                if response.status() != StatusCode::PARTIAL_CONTENT {
                    return Err(format!("官网下载服务返回 HTTP {}，当前不支持从这里继续下载。", response.status().as_u16()));
                }
                let range_ok = response.headers().get(CONTENT_RANGE).and_then(|v| v.to_str().ok()).and_then(parse_content_range)
                    .map(|(start, _, total)| start == downloaded && total == asset.size).unwrap_or(false);
                if !range_ok {
                    return Err("官网文件在下载过程中发生了变化或范围不匹配，已停止。请重新点击获取最新版。".into());
                }
                let mut read_failed: Option<String> = None;
                loop {
                    if let Some(end) = pause_or_cancel(state, id, &control, &mut out, downloaded)? { return Ok(end); }
                    match response.read(&mut buffer) {
                        Ok(0) => break,
                        Ok(n) => {
                            if downloaded + n as u64 > asset.size { return Err("官网返回的数据超出预期文件大小，已停止。".into()); }
                            out.write_all(&buffer[..n]).map_err(|e| format!("写入下载文件失败：{e}"))?;
                            downloaded += n as u64;
                            window_bytes += n as u64;
                            let elapsed = window_start.elapsed();
                            let speed = if elapsed >= Duration::from_millis(400) {
                                let value = (window_bytes as f64 / elapsed.as_secs_f64()) as u64;
                                window_start = Instant::now(); window_bytes = 0;
                                Some(value)
                            } else { None };
                            set_task(state, id, |t| { t.downloaded = downloaded; if let Some(value) = speed { t.speed = value; } });
                            if downloaded >= asset.size { break; }
                        }
                        Err(e) => {
                            if control.cancel.load(Ordering::Relaxed) || control.pause.load(Ordering::Relaxed) {
                                if let Some(end) = pause_or_cancel(state, id, &control, &mut out, downloaded)? { return Ok(end); }
                            }
                            read_failed = Some(e.to_string());
                            break;
                        }
                    }
                }
                drop(response);
                if downloaded >= asset.size { break; }
                if let Some(e) = read_failed { last_error = e; }
                else if downloaded == before { last_error = "服务器提前结束了数据流".into(); }
                if downloaded > before { failures = 0; } else { failures += 1; }
            }
            Err(e) => { last_error = e.to_string(); failures += 1; }
        }
        if downloaded < asset.size && failures > 0 {
            // Backoff stays interruptible: cancel/pause are honored before retrying.
            thread::sleep(Duration::from_millis(200 * failures as u64));
        }
    }

    out.flush().map_err(|e| format!("保存下载进度失败：{e}"))?;
    drop(out);
    if control.cancel.load(Ordering::Relaxed) { return Ok(WorkerEnd::Canceled); }
    set_task(state, id, |t| { t.status = "verifying".into(); t.downloaded = asset.size; t.total = asset.size; t.speed = 0; t.error = None; });
    let actual = sha256_file(&partial)?;
    if control.cancel.load(Ordering::Relaxed) { return Ok(WorkerEnd::Canceled); }
    if fs::metadata(&partial).map(|m| m.len()).unwrap_or(0) != asset.size { return Err("下载完成但文件大小不一致，已停止保存。".into()); }
    if final_path.exists() { fs::remove_file(&final_path).map_err(|e| format!("无法替换旧的下载文件：{e}"))?; }
    fs::rename(&partial, &final_path).map_err(|e| format!("保存安装包失败：{e}"))?;
    let receipt = Receipt { version: asset.version.clone(), file_name: asset.file_name.clone(), size: asset.size, sha256: actual.clone(), verified_at: now_iso(), source_url: asset.url.clone() };
    let receipt_bytes = serde_json::to_vec_pretty(&receipt).map_err(|e| e.to_string())?;
    if let Err(e) = atomic_write(&receipt_path(&dir, &asset.version), &receipt_bytes) {
        let _ = fs::remove_file(&final_path);
        return Err(format!("无法保存官网安装包校验记录：{e}"));
    }
    set_task(state, id, |t| { t.status = "downloaded".into(); t.downloaded = asset.size; t.total = asset.size; t.speed = 0; t.error = None; t.saved_path = final_path.to_string_lossy().to_string(); });
    tail_log(&data_root(&state.config()), "download", &format!("official {} downloaded {} sha256 {}", asset.version, asset.size, actual));
    Ok(WorkerEnd::Done)
}

fn format_bytes(n: u64) -> String { format!("{:.1} MB", n as f64 / 1024.0 / 1024.0) }

pub fn pause_download(state: &AppState, id: &str) -> Result<DownloadTask, String> {
    let task = state.tasks.lock().unwrap().get(id).cloned().ok_or("找不到该下载任务，可能已被删除。")?;
    if task.status == "paused" || task.status == "downloaded" { return Ok(task); }
    if task.status == "verifying" { return Err("安装包已接收，正在校验完整性，无需暂停。".into()); }
    if !matches!(task.status.as_str(), "queued" | "downloading") { return Err("该下载任务当前无法暂停。".into()); }
    let control = state.controls.lock().unwrap().get(id).cloned().ok_or("该下载任务已经结束。")?;
    control.pause.store(true, Ordering::Relaxed);
    for _ in 0..100 {
        thread::sleep(Duration::from_millis(50));
        if let Some(current) = state.tasks.lock().unwrap().get(id).cloned() {
            if matches!(current.status.as_str(), "paused" | "failed" | "downloaded") { return Ok(current); }
        } else { return Err("该下载任务已经结束。".into()); }
    }
    Ok(state.tasks.lock().unwrap().get(id).cloned().unwrap_or(task))
}

pub fn resume_download(state: &AppState, id: &str) -> Result<DownloadTask, String> {
    let (task, control) = {
        let mut tasks = state.tasks.lock().unwrap();
        let task = tasks.get_mut(id).ok_or("找不到该下载任务，可能已被删除。")?;
        if task.status != "paused" { return Err("只有已暂停的任务才能继续下载。".into()); }
        task.status = "queued".into(); task.error = None; task.speed = 0;
        (task.clone(), state.controls.lock().unwrap().get(id).cloned().ok_or("该暂停任务的控制状态已丢失，请重新下载。")?)
    };
    control.pause.store(false, Ordering::Relaxed);
    control.cancel.store(false, Ordering::Relaxed);
    let asset = LatestAsset { version: task.version.clone(), url: task.url.clone(), file_name: task.file_name.clone(), size: task.total, release_date: String::new() };
    spawn_worker(state.clone(), id.to_string(), asset);
    Ok(task)
}

/// Remove an unfinished/failed download and its private partial data. Completed installers are
/// delivered files: this command never deletes them (the user can manage them in the opened folder).
pub fn delete_download(state: &AppState, id: &str) -> Result<(), String> {
    let task = state.tasks.lock().unwrap().get(id).cloned().ok_or("找不到该下载任务，可能已被删除。")?;
    match task.status.as_str() {
        "paused" | "failed" => {
            let dir = downloads_dir(state);
            let partial = partial_path(&dir, id);
            if partial.exists() { fs::remove_file(&partial).map_err(|e| format!("删除未完成的下载数据失败：{e}"))?; }
            state.tasks.lock().unwrap().remove(id);
            state.controls.lock().unwrap().remove(id);
            return Ok(());
        }
        "queued" | "downloading" | "verifying" => {
            let control = state.controls.lock().unwrap().get(id).cloned().ok_or("该下载任务已经结束。")?;
            control.cancel.store(true, Ordering::Relaxed);
            for _ in 0..120 {
                thread::sleep(Duration::from_millis(50));
                if !state.tasks.lock().unwrap().contains_key(id) { return Ok(()); }
                if state.tasks.lock().unwrap().get(id).map(|t| t.status == "failed").unwrap_or(false) { return Err("下载已中断，但清理未完成，请再点一次删除。".into()); }
            }
            return Err("正在停止下载，请稍候再点一次删除。".into());
        }
        "downloaded" => return Err("安装包已经下载完成，不属于未完成任务；如需清理文件，请打开下载文件夹手动处理。".into()),
        _ => {}
    }
    state.tasks.lock().unwrap().remove(id);
    state.controls.lock().unwrap().remove(id);
    Ok(())
}

fn find_bundle_runtime(dir: &Path) -> Option<PathBuf> {
    let mut candidates: Vec<(u8, u64, PathBuf)> = fs::read_dir(dir).ok()?.flatten().filter_map(|e| {
        let p = e.path();
        if !p.is_file() || !p.extension().and_then(|s| s.to_str()).map(|s| s.eq_ignore_ascii_case("exe")).unwrap_or(false) { return None; }
        let n = e.file_name().to_string_lossy().to_lowercase();
        if ["uninstall", "uninst", "update", "setup", "helper", "crash", "elevate"].iter().any(|x| n.contains(x)) { return None; }
        let score = if n.contains("dsh") || n.contains("deepseek") || n.contains("harness") { 2 } else { 1 };
        Some((score, e.metadata().ok().map(|m| m.len()).unwrap_or(0), p))
    }).collect();
    candidates.sort_by(|a, b| b.0.cmp(&a.0).then(b.1.cmp(&a.1)));
    candidates.into_iter().next().map(|x| x.2)
}

/// Write our embedded extractor into the app-owned data directory, replacing a damaged copy.
fn ensure_private_extractor(downloads: &Path) -> Result<PathBuf, String> {
    let tools = downloads.join(".tools");
    fs::create_dir_all(&tools).map_err(|e| format!("无法创建千面私有解包工具目录：{e}"))?;
    let path = tools.join("qianmian-7za.exe");
    if !path.is_file() || sha256_file(&path).ok().as_deref() != Some(BUNDLED_EXTRACTOR_SHA256) {
        fs::write(&path, BUNDLED_EXTRACTOR).map_err(|e| format!("无法准备千面内置解包工具：{e}"))?;
    }
    Ok(path)
}

/// Verify the downloaded official installer against our local download receipt, then unpack its
/// payload with our embedded extractor into a private staging directory. The official file stays
/// untouched in `downloads`, and the installer itself is never executed, so no system-wide
/// shortcuts, uninstall registration, or existing DSH installation can be changed by this step.
pub fn prepare_downloaded_runtime(state: &AppState, version: &str) -> Result<PathBuf, String> {
    let _guard = state.try_lock("downloaded-runtime", "下载版安装")?;
    let version = version.trim();
    if !valid_release_version(version) { return Err("下载版本的版本号无效。".into()); }
    let cfg = state.config();
    ensure_layout(&cfg)?;
    let downloads = downloads_dir(state);
    let text = fs::read_to_string(receipt_path(&downloads, version)).map_err(|_| "尚无可用的官网最新版安装包。请在创建实例时点击「获取最新版」，等待下载和校验完成。".to_string())?;
    let receipt: Receipt = serde_json::from_str(&text).map_err(|_| "下载校验记录已损坏，请重新获取官网最新版。".to_string())?;
    if receipt.version != version || !safe_installer_name(&receipt.file_name) || receipt.sha256.len() != 64 || receipt.source_url != official_url() { return Err("下载校验记录与官网来源不匹配，请重新获取最新版。".into()); }
    let installer = downloads.join(&receipt.file_name);
    let metadata = fs::metadata(&installer).map_err(|_| "下载文件夹中找不到已校验的官网安装包，请重新获取最新版。".to_string())?;
    if !metadata.is_file() || metadata.len() != receipt.size { return Err("下载的安装包大小与校验记录不一致，请重新获取官网最新版。".into()); }
    let actual = sha256_file(&installer)?;
    if actual != receipt.sha256 { return Err("下载的安装包已变化，SHA-256 与校验记录不一致。请重新获取官网最新版。".into()); }
    let staging = downloads.join(".runtimes").join(version);
    if let Some(existing) = find_bundle_runtime(&staging) { return Ok(existing); }
    let extractor = ensure_private_extractor(&downloads)?;
    if staging.exists() { fs::remove_dir_all(&staging).map_err(|e| format!("无法清理未完成的版本安装目录：{e}"))?; }
    fs::create_dir_all(&staging).map_err(|e| format!("无法创建版本安装目录：{e}"))?;
    let output = format!("-o{}", staging.to_string_lossy());
    let result = Command::new(&extractor).args(["x", &output, "-y", "-bd", "-bso0", "-bsp0"]).arg(&installer).current_dir(&staging).creation_flags(0x08000000).output().map_err(|e| format!("无法启动千面内置解包工具：{e}"));
    match result {
        Ok(out) if out.status.success() => {}
        Ok(out) => {
            let _ = fs::remove_dir_all(&staging);
            let detail = String::from_utf8_lossy(&out.stderr);
            let summary = detail.lines().rev().take(3).collect::<Vec<_>>().into_iter().rev().collect::<Vec<_>>().join(" ");
            return Err(format!("解包官方安装包失败（退出码 {:?}）：{}", out.status.code(), summary));
        }
        Err(e) => { let _ = fs::remove_dir_all(&staging); return Err(e); }
    }
    if let Some(runtime) = find_bundle_runtime(&staging) { return Ok(runtime); }
    let _ = fs::remove_dir_all(&staging);
    Err(format!("官方安装包解包完成，但未找到 DSH 桌面主程序；该版本可能更改了安装包格式（{}）。", staging.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recognizes_official_names_and_prerelease_versions() {
        assert_eq!(parse_disposition_filename("attachment; filename=\"deepseek-harness-0.3.0-rc.4-win-x64.exe\"").as_deref(), Some("deepseek-harness-0.3.0-rc.4-win-x64.exe"));
        assert_eq!(version_from_file_name("deepseek-harness-0.3.0-rc.4-win-x64.exe").as_deref(), Some("0.3.0-rc.4"));
        assert_eq!(version_from_file_name("deepseek-harness-0.38.1-win-x64.exe").as_deref(), Some("0.38.1"));
        assert!(valid_release_version("0.3.0-rc.4"));
        assert!(valid_release_version("0.38.1"));
        for bad in ["../0.38.1", "0.38", "0.38.1;calc", "0.38..1", ""] { assert!(!valid_release_version(bad), "{bad}"); }
        for bad in ["../x.exe", "foo/bar.exe", "foo\\bar.exe", "a:b.exe", "not-an-exe.txt", "a\"b.exe", ""] { assert!(parse_disposition_filename(bad).is_none(), "{bad}"); }
        assert!(version_from_file_name("other-1.2.3-win-x64.exe").is_none());
        assert!(safe_installer_name("deepseek-harness-0.3.0-rc.4-win-x64.exe"));
        assert!(!safe_installer_name("../deepseek-harness-0.3.0.exe"));
        assert!(!safe_installer_name("folder/installer.exe"));
    }

    #[test]
    fn parses_range_metadata_strictly() {
        assert_eq!(parse_content_range("bytes 0-0/312770288"), Some((0, 0, 312770288)));
        assert_eq!(parse_content_range("bytes 512-1023/2048"), Some((512, 1023, 2048)));
        assert!(parse_content_range("bytes */312770288").is_none());
        assert!(parse_content_range("bytes 0-0/*").is_none());
        assert!(parse_content_range("bytes 5-2/20").is_none());
        assert!(parse_content_range("bytes 0-20/20").is_none());
        assert_eq!(normalized_http_date("Thu, 17 Dec 2026 13:05:48 GMT"), "2026-12-17T13:05:48Z");
    }

    #[test]
    fn sha256_matches_known_vector() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("target").join("qianmian-download-tests");
        fs::create_dir_all(&dir).unwrap();
        let file = dir.join("abc.bin");
        fs::write(&file, b"abc").unwrap();
        assert_eq!(sha256_file(&file).unwrap(), "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
        fs::write(&file, b"abd").unwrap();
        assert_ne!(sha256_file(&file).unwrap(), "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
        let _ = fs::remove_file(&file);
    }

    /// A tiny local range server. It lets the automated tests exercise the real HTTP worker,
    /// including a slow stream that can be paused, resumed, canceled and finally hashed.
    struct RangeFixture {
        url: String,
        stop: Arc<std::sync::atomic::AtomicBool>,
        hits: Arc<std::sync::atomic::AtomicUsize>,
        thread: Option<thread::JoinHandle<()>>,
    }

    impl RangeFixture {
        fn start(total: u64) -> Self {
            use std::io::BufRead;
            use std::net::TcpListener;
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            listener.set_nonblocking(true).unwrap();
            let address = listener.local_addr().unwrap();
            let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
            let hits = Arc::new(std::sync::atomic::AtomicUsize::new(0));
            let server_stop = stop.clone();
            let server_hits = hits.clone();
            let thread = thread::spawn(move || {
                while !server_stop.load(Ordering::Relaxed) {
                    let (mut stream, _) = match listener.accept() {
                        Ok(pair) => pair,
                        Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                            thread::sleep(Duration::from_millis(1));
                            continue;
                        }
                        Err(_) => break,
                    };
                    let _ = stream.set_nonblocking(false);
                    let _ = stream.set_nodelay(true);
                    let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
                    let mut reader = std::io::BufReader::new(stream.try_clone().unwrap());
                    let mut request_line = String::new();
                    if reader.read_line(&mut request_line).is_err() { continue; }
                    let mut headers = String::new();
                    loop {
                        let mut line = String::new();
                        match reader.read_line(&mut line) {
                            Ok(0) => break,
                            Ok(_) if line == "\r\n" => break,
                            Ok(_) => headers.push_str(&line.to_ascii_lowercase()),
                            Err(_) => break,
                        }
                    }
                    let Some(range) = headers.lines().find_map(|line| line.strip_prefix("range: ")) else { continue; };
                    let Some((start, end)) = range.trim().strip_prefix("bytes=").and_then(|v| v.split_once('-')) else { continue; };
                    let (Ok(start), Ok(end)) = (start.parse::<u64>(), end.parse::<u64>()) else { continue; };
                    if start > end || end >= total { continue; }
                    let body_end = if start == 0 && end == 0 { 0 } else { end.min(total - 1) };
                    let length = body_end - start + 1;
                    let reply = format!(
                        "HTTP/1.1 206 Partial Content\r\nContent-Type: application/vnd.microsoft.portable-executable\r\nContent-Disposition: attachment; filename=\"deepseek-harness-0.9.0-rc.2-win-x64.exe\"\r\nContent-Range: bytes {}-{}/{}\r\nContent-Length: {}\r\nLast-Modified: Thu, 17 Dec 2026 13:05:48 GMT\r\nAccept-Ranges: bytes\r\nConnection: close\r\n\r\n",
                        start, body_end, total, length
                    );
                    if stream.write_all(reply.as_bytes()).is_err() { continue; }
                    server_hits.fetch_add(1, Ordering::Relaxed);
                    let probe = start == 0 && end == 0;
                    let mut offset = 0u64;
                    let mut failed = false;
                    while offset < length {
                        let n = (length - offset).min(if probe { 1 } else { 8192 }) as usize;
                        let mut bytes = Vec::with_capacity(n);
                        for i in 0..n {
                            let at = (start + offset + i as u64) as u32;
                            bytes.push(((at.wrapping_mul(31).wrapping_add(at / 251)) % 251) as u8);
                        }
                        if stream.write_all(&bytes).is_err() { failed = true; break; }
                        offset += n as u64;
                        if !probe { thread::sleep(Duration::from_millis(3)); }
                    }
                    let _ = failed;
                }
            });
            Self {
                url: format!("http://{address}/desktop/dsh-latest-windows-x64.exe?fixture=1"),
                stop,
                hits,
                thread: Some(thread),
            }
        }
    }

    impl Drop for RangeFixture {
        fn drop(&mut self) {
            self.stop.store(true, Ordering::Relaxed);
            if let Some(thread) = self.thread.take() { let _ = thread.join(); }
        }
    }

    fn wait_for_download(state: &AppState, id: &str, predicate: impl Fn(&DownloadTask) -> bool) -> DownloadTask {
        let deadline = Instant::now() + Duration::from_secs(25);
        loop {
            let task = state.tasks.lock().unwrap().get(id).cloned().expect("下载任务在等待期间消失");
            if predicate(&task) { return task; }
            assert_ne!(task.status, "failed", "下载失败：{}", task.error.unwrap_or_default());
            assert!(Instant::now() < deadline, "等待下载状态超时：{} / {}", task.status, task.downloaded);
            thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    fn official_channel_discovers_one_latest_pauses_resumes_deletes_and_verifies() {
        use crate::models::Config;
        use crate::state::Inner;
        use std::collections::{HashMap, HashSet};

        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("target").join(format!("qianmian-download-integration-{}", new_id()));
        fs::create_dir_all(&root).unwrap();
        let cfg = Config { data_root: root.join("data").to_string_lossy().to_string(), ..Config::default() };
        let state = AppState(Arc::new(Inner {
            config: std::sync::Mutex::new(cfg),
            ops: std::sync::Mutex::new(HashSet::new()),
            tasks: std::sync::Mutex::new(HashMap::new()),
            controls: std::sync::Mutex::new(HashMap::new()),
        }));
        let total = 5 * 1024 * 1024 + 12345;
        let fixture = RangeFixture::start(total);
        *TEST_SOURCE_URL.get_or_init(|| std::sync::Mutex::new(None)).lock().unwrap() = Some(fixture.url.clone());

        let latest = latest_release(&state).unwrap();
        assert_eq!(latest.version, "0.9.0-rc.2");
        assert_eq!(latest.file_name, "deepseek-harness-0.9.0-rc.2-win-x64.exe");
        assert_eq!(latest.size, total);
        assert_eq!(latest.release_date, "2026-12-17T13:05:48Z");
        assert!(!latest.downloaded);
        assert!(downloaded_versions(&state).unwrap().is_empty());

        let task = start_latest_download(&state).unwrap();
        wait_for_download(&state, &task.id, |t| t.status == "downloading" && t.downloaded > 0);
        let paused = pause_download(&state, &task.id).unwrap();
        assert_eq!(paused.status, "paused");
        assert!(paused.downloaded > 0 && paused.downloaded < total);
        let dir = downloads_dir(&state);
        let partial = partial_path(&dir, &task.id);
        assert_eq!(fs::metadata(&partial).unwrap().len(), paused.downloaded);
        thread::sleep(Duration::from_millis(140));
        assert_eq!(state.tasks.lock().unwrap().get(&task.id).unwrap().downloaded, paused.downloaded, "暂停后进度不应继续增长");

        let resumed = resume_download(&state, &task.id).unwrap();
        assert_eq!(resumed.id, task.id);
        wait_for_download(&state, &task.id, |t| t.status == "downloading" && t.downloaded > paused.downloaded);
        assert_eq!(list_downloads(&state).len(), 1, "重复开始不应创建第二个任务");
        assert_eq!(start_latest_download(&state).unwrap().id, task.id, "下载中再次开始应复用现有任务");

        delete_download(&state, &task.id).unwrap();
        assert!(!state.tasks.lock().unwrap().contains_key(&task.id));
        assert!(!state.controls.lock().unwrap().contains_key(&task.id));
        assert!(!partial.exists(), "删除进行中的任务必须清理临时文件");
        assert!(!dir.join(&latest.file_name).exists());
        assert!(!receipt_path(&dir, &latest.version).exists());

        let second = start_latest_download(&state).unwrap();
        assert_ne!(second.id, task.id);
        let done = wait_for_download(&state, &second.id, |t| t.status == "downloaded");
        assert_eq!(done.downloaded, total);
        let final_path = dir.join(&latest.file_name);
        assert_eq!(fs::metadata(&final_path).unwrap().len(), total);
        let receipt: Receipt = serde_json::from_slice(&fs::read(receipt_path(&dir, &latest.version)).unwrap()).unwrap();
        assert_eq!(receipt.source_url, fixture.url);
        assert_eq!(receipt.sha256, sha256_file(&final_path).unwrap());
        let mut expected = Sha256::new();
        let mut buffer = Vec::with_capacity(64 * 1024);
        for start in (0..total).step_by(buffer.capacity()) {
            buffer.clear();
            let end = (start as usize + 64 * 1024).min(total as usize);
            for at in start as usize..end {
                let at = at as u32;
                buffer.push(((at.wrapping_mul(31).wrapping_add(at / 251)) % 251) as u8);
            }
            expected.update(&buffer);
        }
        assert_eq!(receipt.sha256, expected.finalize().iter().map(|b| format!("{b:02x}")).collect::<String>(), "范围重组后的内容必须逐字节一致");
        assert!(fixture.hits.load(Ordering::Relaxed) >= 4, "应实际完成探测、分段、续传及重新下载");

        let verified = latest_release(&state).unwrap();
        assert!(verified.downloaded);
        assert_eq!(verified.sha256, receipt.sha256);
        let local = downloaded_versions(&state).unwrap();
        assert_eq!(local.len(), 1);
        assert_eq!(local[0].downloaded_path, final_path.to_string_lossy());
        let duplicate = start_latest_download(&state).unwrap();
        assert_eq!(duplicate.status, "downloaded");
        assert_eq!(list_downloads(&state).len(), 1, "已完成安装包不应被重复下载");
        assert_eq!(pause_download(&state, &second.id).unwrap().status, "downloaded");

        // A receipt for a different source is not eligible for local-first installation.
        let mut forged = receipt.clone();
        forged.source_url = "https://example.invalid/installer.exe".into();
        fs::write(receipt_path(&dir, &latest.version), serde_json::to_vec(&forged).unwrap()).unwrap();
        assert!(!latest_release(&state).unwrap().downloaded);
        assert!(downloaded_versions(&state).unwrap().is_empty());
        assert!(prepare_downloaded_runtime(&state, &latest.version).is_err());

        *TEST_SOURCE_URL.get().unwrap().lock().unwrap() = None;
        drop(fixture);
        let _ = fs::remove_dir_all(&root);
    }
}
