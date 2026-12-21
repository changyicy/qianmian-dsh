use crate::models::{DownloadTask, ReleaseInfo};
use crate::state::{data_root, ensure_layout, AppState};
use crate::util::*;
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::thread;
use std::time::{Duration, Instant};

#[derive(Debug, serde::Deserialize)]
struct YamlRelease {
    version: String,
    #[serde(default)]
    files: Vec<YamlFile>,
    #[serde(rename = "path", default)]
    path: String,
    #[serde(default)]
    sha512: String,
    #[serde(rename = "releaseDate", default)]
    release_date: String,
}
#[derive(Debug, serde::Deserialize)]
struct YamlFile {
    url: String,
    #[serde(default)]
    size: u64,
    #[serde(default)]
    sha512: String,
}

fn feed_url(state: &AppState) -> Result<String, String> {
    let cfg = state.config();
    let base = cfg.download_feed.trim().trim_end_matches('/');
    if !base.starts_with("https://") { return Err("下载源必须是 HTTPS 地址。".into()); }
    let channel = cfg.channel.trim();
    if channel.is_empty() || !channel.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_') { return Err("更新通道名称无效。".into()); }
    Ok(format!("{base}/{channel}.yml"))
}

pub fn check_releases(state: &AppState) -> Result<Vec<ReleaseInfo>, String> {
    let url = feed_url(state)?;
    let client = reqwest::blocking::Client::builder().timeout(Duration::from_secs(18)).build().map_err(|e| e.to_string())?;
    let resp = client.get(&url).send().map_err(|e| format!("无法连接更新源：{e}"))?;
    if !resp.status().is_success() { return Err(format!("更新源返回 HTTP {}（{}）；该通道可能不存在。", resp.status(), url)); }
    let text = resp.text().map_err(|e| e.to_string())?;
    let y: YamlRelease = serde_yaml::from_str(&text).map_err(|e| format!("更新源清单格式异常：{e}"))?;
    let mut releases = Vec::new();
    if let Some(file) = y.files.first() {
        let abs = if file.url.starts_with("http://") || file.url.starts_with("https://") { file.url.clone() } else { reqwest::Url::parse(&url).and_then(|b| b.join(&file.url)).map(|u| u.to_string()).map_err(|e| e.to_string())? };
        if abs.starts_with("https://") {
            releases.push(ReleaseInfo { file_name: reqwest::Url::parse(&abs).ok().and_then(|u| u.path_segments().and_then(|s| s.last().map(str::to_string))).unwrap_or_else(|| format!("DeepSeek-Harness-{}-win-x64.exe", y.version)), version: y.version.clone(), url: abs, size: file.size, sha512: file.sha512.clone(), release_date: y.release_date.clone(), channel: state.config().channel });
        }
    }
    if releases.is_empty() && !y.path.is_empty() {
        let abs = reqwest::Url::parse(&url).and_then(|b| b.join(&y.path)).map(|u| u.to_string()).map_err(|e| e.to_string())?;
        if abs.starts_with("https://") { releases.push(ReleaseInfo { file_name: Path::new(&y.path).file_name().and_then(|s| s.to_str()).unwrap_or("DeepSeek-Harness-Setup.exe").into(), version: y.version, url: abs, size: 0, sha512: y.sha512, release_date: y.release_date, channel: state.config().channel }); }
    }
    if releases.is_empty() { return Err("更新源未提供 Windows x64 安装包（未发现 files.url 或 path）。".into()); }
    Ok(releases)
}

pub fn list_downloads(state: &AppState) -> Vec<DownloadTask> {
    state.tasks.lock().unwrap().values().cloned().collect()
}

pub fn start_download(state: &AppState, release: ReleaseInfo) -> Result<DownloadTask, String> {
    if !release.url.starts_with("https://") || !release.sha512.starts_with("v1:") { return Err("安装包缺少 HTTPS 地址或 v1 SHA-512 校验值，已拒绝下载。".into()); }
    if release.version.trim().is_empty() || release.version.len() > 80 || release.version.contains(['/', '\\', ':', '*', '?', '"', '<', '>', '|', ' ']) { return Err("版本号格式无效。".into()); }
    let cfg = state.config();
    ensure_layout(&cfg)?;
    let id = new_id();
    let mut task = DownloadTask { id: id.clone(), version: release.version.clone(), url: release.url.clone(), file_name: release.file_name.clone(), saved_path: String::new(), status: "queued".into(), downloaded: 0, total: release.size, speed: 0, error: None };
    state.tasks.lock().unwrap().insert(id.clone(), task.clone());
    let state2 = state.clone();
    thread::spawn(move || {
        let res = download_worker(&state2, &id, &release);
        if let Err(e) = res {
            if let Some(t) = state2.tasks.lock().unwrap().get_mut(&id) { t.status = "failed".into(); t.error = Some(e.clone()); t.speed = 0; }
            tail_log(&data_root(&state2.config()), "download", &format!("version {} failed: {e}", release.version));
        }
    });
    Ok(task)
}

fn download_worker(state: &AppState, id: &str, release: &ReleaseInfo) -> Result<(), String> {
    let cfg = state.config();
    let dir = data_root(&cfg).join("downloads");
    let safe_file = Path::new(&release.file_name).file_name().ok_or("文件名无效")?.to_string_lossy().to_string();
    let final_path = dir.join(safe_file);
    let partial = dir.join(format!("{id}.download"));
    {
        if let Some(t) = state.tasks.lock().unwrap().get_mut(id) { t.status = "downloading".into(); t.saved_path = final_path.to_string_lossy().to_string(); }
    }
    let result = (|| -> Result<(), String> {
        let client = reqwest::blocking::Client::builder().timeout(Duration::from_secs(45)).connect_timeout(Duration::from_secs(15)).build().map_err(|e| e.to_string())?;
        let mut resp = client.get(&release.url).send().map_err(|e| format!("下载失败：{e}"))?;
        if !resp.status().is_success() { return Err(format!("下载服务器返回 HTTP {}。", resp.status())); }
        if release.size > 0 && resp.content_length().map(|n| n != release.size).unwrap_or(false) { return Err("服务器文件大小与版本清单不一致，已中止。".into()); }
        let total = resp.content_length().unwrap_or(release.size);
        { let mut map = state.tasks.lock().unwrap(); if let Some(t) = map.get_mut(id) { t.total = total; } }
        let mut out = File::create(&partial).map_err(|e| format!("无法创建下载文件：{e}"))?;
        let mut buf = vec![0u8; 256 * 1024];
        let mut downloaded = 0u64;
        let mut window_start = Instant::now();
        let mut window_bytes = 0u64;
        loop {
            let n = resp.read(&mut buf).map_err(|e| format!("下载中断：{e}"))?;
            if n == 0 { break; }
            out.write_all(&buf[..n]).map_err(|e| format!("写入下载文件失败：{e}"))?;
            downloaded += n as u64; window_bytes += n as u64;
            let elapsed = window_start.elapsed();
            let mut map = state.tasks.lock().unwrap();
            if let Some(t) = map.get_mut(id) {
                t.downloaded = downloaded;
                if elapsed >= Duration::from_millis(350) { t.speed = (window_bytes as f64 / elapsed.as_secs_f64()) as u64; window_start = Instant::now(); window_bytes = 0; }
            }
        }
        out.flush().map_err(|e| e.to_string())?;
        drop(out);
        if total > 0 && downloaded != total { let _ = fs::remove_file(&partial); return Err(format!("下载不完整：收到 {downloaded} 字节，预期 {total} 字节。")); }
        { if let Some(t) = state.tasks.lock().unwrap().get_mut(id) { t.status = "verifying".into(); t.speed = 0; } }
        let (encoded, _) = sha512_file(&partial)?;
        let expected = release.sha512.strip_prefix("v1:").unwrap_or(&release.sha512);
        if encoded != expected { let _ = fs::remove_file(&partial); return Err("安装包 SHA-512 校验失败，文件可能损坏或被篡改，已拒绝。".into()); }
        if final_path.exists() { let _ = fs::remove_file(&final_path); }
        fs::rename(&partial, &final_path).map_err(|e| format!("保存安装包失败：{e}"))?;
        { if let Some(t) = state.tasks.lock().unwrap().get_mut(id) { t.status = "downloaded".into(); t.total = downloaded; t.saved_path = final_path.to_string_lossy().to_string(); } }
        Ok(())
    })();
    if result.is_err() { let _ = fs::remove_file(&partial); }
    result
}

pub fn install_downloaded(state: &AppState, task_id: &str) -> Result<String, String> {
    let _guard = state.try_lock("installer", "版本安装")?;
    let task = state.tasks.lock().unwrap().get(task_id).cloned().ok_or("找不到下载任务。")?;
    if task.status != "downloaded" { return Err("该任务尚未下载并校验完成。".into()); }
    let installer = PathBuf::from(&task.saved_path);
    if !installer.is_file() { return Err("安装包文件已不存在。".into()); }
    let cfg = state.config();
    ensure_layout(&cfg)?;
    let version = task.version.trim();
    if version.is_empty() || version.contains(['/', '\\', ':', '*', '?', '"', '<', '>', '|', ' ']) { return Err("版本号无效。".into()); }
    let dir = data_root(&cfg).join("versions").join(version);
    fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    // NSIS installers used by the desktop build accept /S and /D=<dir> (the /D argument must be last).
    let arg = format!("/D={}", dir.to_string_lossy());
    let mut cmd = Command::new(&installer);
    cmd.args(["/S", &arg]);
    use std::os::windows::process::CommandExt;
    cmd.creation_flags(0x08000000);
    let status = cmd.status().map_err(|e| format!("无法启动安装程序：{e}"))?;
    if !status.success() { return Err(format!("安装程序退出码 {:?}；请检查系统权限或手动运行下载的安装包。", status.code())); }
    let has_runtime = walkdir::WalkDir::new(&dir).max_depth(6).into_iter().filter_map(Result::ok).any(|e| e.file_type().is_file() && e.file_name().to_string_lossy().to_lowercase().contains("deepseek") && e.path().extension().and_then(|s| s.to_str()).map(|s| s.eq_ignore_ascii_case("exe")).unwrap_or(false) && !e.file_name().to_string_lossy().to_lowercase().contains("setup") && !e.file_name().to_string_lossy().to_lowercase().contains("uninstall"));
    if !has_runtime { return Err(format!("安装程序已结束，但未在 {} 找到 DSH 运行时。该安装包可能不遵守 /S /D 静默安装参数，需要解包或手动安装适配。", dir.display())); }
    Ok(format!("版本 {version} 已安装到 {}", dir.display()))
}
