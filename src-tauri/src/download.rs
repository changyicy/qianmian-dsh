//! Official GitHub version discovery + official NSIS installer download/install.
//!
//! GitHub releases provide the authoritative version list; the official CDN
//! (`installer_url`) serves the current Windows NSIS installer. Installed
//! versions live under `<data_root>/downloads/<version>/` with an official
//! receipt, and are shared by all 千面 instances.

use crate::models::{DownloadTask, ReleaseInfo};
use crate::official;
use crate::progress::ProgressReporter;
use crate::state::AppState;
use crate::util::{atomic_write, normalize_path, now_iso};
use reqwest::blocking::Client;
use std::fs;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

const CHUNK_BYTES: u64 = 8 * 1024 * 1024;
const USER_AGENT: &str = "QianmianDsh/2.0 (official-GitHub-release-check)";

static PAUSE_FLAG: Mutex<Option<Arc<AtomicBool>>> = Mutex::new(None);

pub fn downloads_dir(cfg: &crate::models::Config) -> PathBuf {
    Path::new(&cfg.data_root).join("downloads")
}

fn pending_dir(cfg: &crate::models::Config) -> PathBuf { downloads_dir(cfg).join(".pending") }
fn task_file(cfg: &crate::models::Config) -> PathBuf { downloads_dir(cfg).join(".download-task.json") }

fn valid_version(v: &str) -> bool {
    !v.is_empty() && v.len() <= 64 && v.chars().all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-' || c == '_')
}

pub fn installed_root(cfg: &crate::models::Config, version: &str) -> Option<PathBuf> {
    if !valid_version(version) { return None; }
    Some(downloads_dir(cfg).join(version))
}

fn client() -> Client {
    Client::builder().timeout(Duration::from_secs(30)).user_agent(USER_AGENT).build().unwrap_or_else(|_| Client::new())
}

fn parse_disposition_filename(value: &str) -> Option<String> {
    let lower = value.to_ascii_lowercase();
    let start = lower.find("filename=")? + "filename=".len();
    let rest = value[start..].trim();
    let name = rest.trim_matches('"').split(';').next().unwrap_or("").trim().trim_matches('"');
    let name = name.rsplit('/').next()?.rsplit('\\').next()?;
    if name.is_empty() || name.contains("..") { None } else { Some(name.to_string()) }
}

/// Probe the official CDN installer for its exact version and size.
pub fn probe_latest_asset(cfg: &crate::models::Config) -> Result<(String, String, u64), String> {
    let url = cfg.installer_url.trim();
    if !url.starts_with("https://") { return Err("官方安装包地址必须使用 HTTPS。".into()); }
    let resp = client().get(url).header("Range", "bytes=0-0").send().map_err(|e| format!("连接官方下载源失败：{e}"))?;
    if !resp.status().is_success() && resp.status().as_u16() != 206 {
        return Err(format!("官方下载源返回 HTTP {}", resp.status().as_u16()));
    }
    let content_range = resp.headers().get("content-range").and_then(|v| v.to_str().ok()).unwrap_or("");
    let total = content_range.rsplit('/').next().and_then(|s| s.parse::<u64>().ok())
        .or_else(|| resp.content_length())
        .unwrap_or(0);
    let file_name = resp.headers().get("content-disposition").and_then(|v| v.to_str().ok())
        .and_then(parse_disposition_filename)
        .unwrap_or_else(|| "dsh-latest-windows-x64.exe".into());
    let version = official::version_from_installer_name(&file_name)
        .ok_or_else(|| format!("无法从官方安装包文件名识别版本：{file_name}"))?;
    Ok((version, file_name, total))
}

fn receipt_info(cfg: &crate::models::Config, version: &str) -> Option<(bool, String, String)> {
    let root = installed_root(cfg, version)?;
    let receipt = official::read_receipt(&root)?;
    let exe = Path::new(&receipt.exe);
    if !exe.is_file() { return None; }
    Some((true, normalize_path(&root), normalize_path(exe)))
}

/// Official GitHub release versions, annotated with locally downloaded status.
pub fn github_releases(cfg: &crate::models::Config) -> Result<Vec<ReleaseInfo>, String> {
    let url = cfg.download_feed.trim();
    if !url.starts_with("https://") { return Err("GitHub 版本源必须使用 HTTPS。".into()); }
    let resp = client().get(url).query(&[("per_page", "30")]).send().map_err(|e| format!("连接 GitHub 失败：{e}"))?;
    if !resp.status().is_success() {
        return Err(format!("GitHub 返回 HTTP {}（可能触发访问频率限制）", resp.status().as_u16()));
    }
    let raw: serde_json::Value = resp.json().map_err(|e| format!("解析 GitHub 版本列表失败：{e}"))?;
    let array = raw.as_array().ok_or("GitHub 返回的数据不是版本列表。")?;
    let latest_asset = probe_latest_asset(cfg).ok();
    let latest = latest_asset.as_ref().map(|(v, _, _)| v.clone());
    let mut list = Vec::new();
    for item in array {
        let tag = item.get("tag_name").and_then(|v| v.as_str()).unwrap_or("");
        let version = tag.strip_prefix("dsh-v").or_else(|| tag.strip_prefix('v')).unwrap_or(tag);
        if !valid_version(version) { continue; }
        let (downloaded, installed_path, _) = receipt_info(cfg, version).unwrap_or((false, String::new(), String::new()));
        let is_latest = latest.as_deref() == Some(version);
        let file_name = if is_latest {
            latest_asset.as_ref().map(|(_, f, _)| f.clone()).unwrap_or_else(|| "dsh-latest-windows-x64.exe".into())
        } else { String::new() };
        list.push(ReleaseInfo {
            version: version.into(),
            tag: tag.into(),
            url: if is_latest { cfg.installer_url.clone() } else { String::new() },
            size: 0,
            sha256: String::new(),
            release_date: item.get("published_at").and_then(|v| v.as_str()).unwrap_or("").into(),
            channel: if item.get("prerelease").and_then(|v| v.as_bool()).unwrap_or(false) { "prerelease".into() } else { "stable".into() },
            file_name,
            downloaded,
            downloaded_path: installed_path.clone(),
            installed_path,
            prerelease: item.get("prerelease").and_then(|v| v.as_bool()).unwrap_or(false),
            latest: is_latest,
        });
    }
    Ok(list)
}

pub fn latest_release(state: &AppState) -> Result<ReleaseInfo, String> {
    let cfg = state.config();
    let (version, file_name, size) = probe_latest_asset(&cfg)?;
    let (downloaded, installed_path, _) = receipt_info(&cfg, &version).unwrap_or((false, String::new(), String::new()));
    let gh = github_releases(&cfg).ok().and_then(|list| list.into_iter().find(|r| r.version == version));
    Ok(ReleaseInfo {
        version,
        tag: gh.as_ref().map(|r| r.tag.clone()).unwrap_or_default(),
        url: cfg.installer_url.clone(),
        size,
        sha256: String::new(),
        release_date: gh.as_ref().map(|r| r.release_date.clone()).unwrap_or_default(),
        channel: gh.as_ref().map(|r| r.channel.clone()).unwrap_or_else(|| "stable".into()),
        file_name,
        downloaded,
        downloaded_path: installed_path.clone(),
        installed_path,
        prerelease: gh.as_ref().map(|r| r.prerelease).unwrap_or(false),
        latest: true,
    })
}

/// Versions installed from the official NSIS installer into `<data_root>/downloads/<version>`.
pub fn downloaded_versions(state: &AppState) -> Result<Vec<ReleaseInfo>, String> {
    let cfg = state.config();
    let dir = downloads_dir(&cfg);
    let mut list = Vec::new();
    if let Ok(entries) = fs::read_dir(&dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            if !path.is_dir() || path.file_name().and_then(|s| s.to_str()) == Some(".pending") { continue; }
            let Some(receipt) = official::read_receipt(&path) else { continue };
            if !valid_version(&receipt.version) { continue; }
            let exe = Path::new(&receipt.exe);
            if !exe.is_file() { continue; }
            list.push(ReleaseInfo {
                version: receipt.version.clone(),
                tag: String::new(),
                url: String::new(),
                size: 0,
                sha256: receipt.installer_sha256.clone(),
                release_date: receipt.installed_at.clone(),
                channel: "official".into(),
                file_name: receipt.installer_name.clone(),
                downloaded: true,
                downloaded_path: normalize_path(&path),
                installed_path: normalize_path(&path),
                prerelease: false,
                latest: false,
            });
        }
    }
    list.sort_by(|a, b| b.release_date.cmp(&a.release_date));
    Ok(list)
}

pub fn installed_exe_for_version(cfg: &crate::models::Config, version: &str) -> Option<PathBuf> {
    let root = installed_root(cfg, version)?;
    let exe = official::find_official_exe(&root)?;
    if official::read_receipt(&root).is_some() { Some(exe) } else { None }
}

pub fn prepare_downloaded_runtime(state: &AppState, version: &str) -> Result<PathBuf, String> {
    let cfg = state.config();
    let chosen = if version.is_empty() {
        downloaded_versions(state)?.into_iter().next().map(|r| r.version)
    } else { Some(version.to_string()) };
    let Some(version) = chosen else { return Err("下载管理中没有已安装的官方版本，请先在「下载管理」下载最新版 DSH。".into()); };
    installed_exe_for_version(&cfg, &version)
        .ok_or_else(|| format!("官方版本 {version} 未安装或程序不完整，请重新下载。"))
}

/// Choice 2 in create-instance: accept an already installed official EXE,
/// or silently install an official NSIS installer into the downloads folder.
pub fn prepare_local_source(state: &AppState, path: &Path) -> Result<(PathBuf, String), String> {
    if !path.exists() { return Err("选择的官方程序路径不存在。".into()); }
    if let Some(exe) = official::find_official_exe(path) {
        return Ok((exe, "官方已安装程序".into()));
    }
    if path.is_file() && path.extension().and_then(|s| s.to_str()).map(|s| s.eq_ignore_ascii_case("exe")).unwrap_or(false) {
        let version = official::version_from_installer_name(&path.file_name().unwrap_or_default().to_string_lossy())
            .ok_or("无法识别官方安装包版本，请直接选择已安装的 DeepSeek Harness.exe。")?;
        let cfg = state.config();
        let root = installed_root(&cfg, &version).ok_or("版本名无效。")?;
        let silent = ProgressReporter::silent("install_local_source");
        let exe = official::install_official_exe(path, &version, &root, &silent)?;
        return Ok((exe, version));
    }
    Err("请选择官方 DeepSeek Harness.exe（或官方安装目录 / 官方安装包）。".into())
}

fn read_task(cfg: &crate::models::Config) -> Option<DownloadTask> {
    let text = fs::read_to_string(task_file(cfg)).ok()?;
    serde_json::from_str(&text).ok()
}

fn write_task(cfg: &crate::models::Config, task: &DownloadTask) -> Result<(), String> {
    atomic_write(&task_file(cfg), &serde_json::to_vec_pretty(task).map_err(|e| e.to_string())?)
}

pub fn list_downloads(state: &AppState) -> Vec<DownloadTask> {
    read_task(&state.config()).into_iter().collect()
}

fn pause_handle() -> &'static Mutex<Option<Arc<AtomicBool>>> { &PAUSE_FLAG }

pub fn start_latest_download(state: &AppState) -> Result<DownloadTask, String> {
    let cfg = state.config();
    let (version, file_name, total) = probe_latest_asset(&cfg)?;
    if receipt_info(&cfg, &version).is_some() {
        return Err(format!("官方版本 {version} 已下载并安装，无需重复下载。"));
    }
    if let Some(existing) = read_task(&cfg) {
        if matches!(existing.status.as_str(), "downloading" | "queued" | "paused" | "verifying") {
            return Ok(existing);
        }
    }
    let task = DownloadTask {
        id: format!("dl-{version}"),
        created_at: now_iso(),
        version,
        url: cfg.installer_url.clone(),
        file_name,
        saved_path: normalize_path(&pending_dir(&cfg)),
        status: "downloading".into(),
        downloaded: 0,
        total,
        speed: 0,
        error: None,
    };
    let flag = Arc::new(AtomicBool::new(false));
    *pause_handle().lock().map_err(|_| "下载状态锁异常。".to_string())? = Some(flag);
    write_task(&cfg, &task)?;
    fs::create_dir_all(pending_dir(&cfg)).map_err(|e| e.to_string())?;
    Ok(task)
}

pub fn pause_download(state: &AppState, id: &str) -> Result<DownloadTask, String> {
    let cfg = state.config();
    let mut task = read_task(&cfg).ok_or("没有正在进行的下载任务。")?;
    if task.id != id { return Err("下载任务标识不匹配。".into()); }
    if matches!(task.status.as_str(), "downloading" | "queued") {
        if let Ok(guard) = pause_handle().lock() {
            if let Some(flag) = guard.as_ref() { flag.store(true, Ordering::SeqCst); }
        }
        task.status = "paused".into();
        write_task(&cfg, &task)?;
    }
    Ok(task)
}

pub fn resume_download(state: &AppState, id: &str) -> Result<DownloadTask, String> {
    let cfg = state.config();
    let mut task = read_task(&cfg).ok_or("没有可继续的下载任务。")?;
    if task.id != id { return Err("下载任务标识不匹配。".into()); }
    if task.status == "paused" {
        task.status = "downloading".into();
        task.error = None;
        if let Ok(guard) = pause_handle().lock() {
            if let Some(flag) = guard.as_ref() { flag.store(false, Ordering::SeqCst); }
        }
        write_task(&cfg, &task)?;
    }
    Ok(task)
}

pub fn delete_download(state: &AppState, id: &str) -> Result<(), String> {
    let cfg = state.config();
    let task = read_task(&cfg).ok_or("没有可删除的下载任务。")?;
    if task.id != id { return Err("下载任务标识不匹配。".into()); }
    if let Ok(mut guard) = pause_handle().lock() {
        if let Some(flag) = guard.as_ref() { flag.store(true, Ordering::SeqCst); }
        *guard = None;
    }
    let _ = fs::remove_file(task_file(&cfg));
    let _ = fs::remove_dir_all(pending_dir(&cfg));
    Ok(())
}

/// Run the active download on a background thread; called by the frontend loop.
pub fn pump_download(state: &AppState) -> Result<DownloadTask, String> {
    let cfg = state.config();
    let mut task = read_task(&cfg).ok_or("没有下载任务。")?;
    let flag = pause_handle().lock().map_err(|_| "下载状态锁异常。".to_string())?.clone()
        .unwrap_or_else(|| Arc::new(AtomicBool::new(false)));
    if task.status == "paused" || flag.load(Ordering::SeqCst) {
        if task.status != "paused" { task.status = "paused".into(); write_task(&cfg, &task)?; }
        return Ok(task);
    }
    if task.status == "done" { return Ok(task); }
    let partial = pending_dir(&cfg).join(&task.file_name);
    fs::create_dir_all(pending_dir(&cfg)).map_err(|e| e.to_string())?;
    let mut start = if partial.is_file() { fs::metadata(&partial).map(|m| m.len()).unwrap_or(0) } else { 0 };
    if start > task.total && task.total > 0 {
        let _ = fs::remove_file(&partial);
        start = 0;
    }
    let req = client().get(&task.url);
    let req = if start > 0 { req.header("Range", format!("bytes={start}-")) } else { req };
    let mut resp = match req.send() {
        Ok(r) => r,
        Err(e) => { task.error = Some(format!("网络中断：{e}")); write_task(&cfg, &task)?; return Ok(task); }
    };
    if start > 0 && resp.status() != reqwest::StatusCode::PARTIAL_CONTENT {
        let _ = fs::remove_file(&partial);
        start = 0;
        resp = client().get(&task.url).send().map_err(|e| format!("重新连接失败：{e}"))?;
    }
    if !resp.status().is_success() {
        task.status = "failed".into();
        task.error = Some(format!("官方下载源返回 HTTP {}", resp.status().as_u16()));
        write_task(&cfg, &task)?;
        return Ok(task);
    }
    if task.total == 0 { task.total = resp.content_length().unwrap_or(0); }
    let mut file = fs::OpenOptions::new().create(true).write(true).open(&partial).map_err(|e| e.to_string())?;
    file.seek(SeekFrom::End(0)).map_err(|e| e.to_string())?;
    let mut buf = vec![0u8; 128 * 1024];
    let mut transferred = 0u64;
    loop {
        if flag.load(Ordering::SeqCst) {
            task.status = "paused".into();
            write_task(&cfg, &task)?;
            return Ok(task);
        }
        let n = match resp.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) => { task.error = Some(format!("传输中断：{e}")); write_task(&cfg, &task)?; return Ok(task); }
        };
        file.write_all(&buf[..n]).map_err(|e| e.to_string())?;
        transferred += n as u64;
        if transferred >= CHUNK_BYTES {
            file.flush().map_err(|e| e.to_string())?;
            task.downloaded = start + transferred;
            task.speed = transferred;
            write_task(&cfg, &task)?;
            transferred = 0;
        }
    }
    file.flush().map_err(|e| e.to_string())?;
    drop(file);
    task.downloaded = start + transferred;
    if task.total > 0 && task.downloaded < task.total {
        task.error = Some("下载不完整，可点击继续恢复。".into());
        write_task(&cfg, &task)?;
        return Ok(task);
    }
    task.status = "verifying".into();
    task.error = None;
    write_task(&cfg, &task)?;
    let root = installed_root(&cfg, &task.version).ok_or("版本名无效。")?;
    match official::install_official_exe(&partial, &task.version, &root, &ProgressReporter::silent("install_official_exe")) {
        Ok(_) => {
            let _ = fs::remove_file(&partial);
            let _ = fs::remove_dir_all(pending_dir(&cfg));
            let _ = fs::remove_file(task_file(&cfg));
            task.status = "done".into();
            Ok(task)
        }
        Err(e) => {
            task.status = "failed".into();
            task.error = Some(e);
            write_task(&cfg, &task)?;
            Ok(task)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn version_and_paths_are_safe() {
        let cfg = crate::models::Config { data_root: r"D:\qm\root".into(), ..Default::default() };
        assert_eq!(installed_root(&cfg, "0.3.0-rc.4").unwrap().to_string_lossy(), r"D:\qm\root\downloads\0.3.0-rc.4");
        assert!(installed_root(&cfg, "../../evil").is_none());
        assert!(valid_version("0.3.0-rc.4"));
        assert!(!valid_version("a/b"));
        assert_eq!(parse_disposition_filename("attachment; filename=\"deepseek-harness-0.3.0-rc.4-win-x64.exe\"").as_deref(), Some("deepseek-harness-0.3.0-rc.4-win-x64.exe"));
    }
}
