//! Official DSH acquisition used by instance creation.
//!
//! There is no separate download manager: a new instance either copies a
//! user-selected local runtime or prepares a chosen Windows release from the
//! official channel. The current release comes from DeepSeek's official
//! update feed; older releases use the community-maintained release archive's
//! links, but only after the URL is confirmed to be an exact installer on
//! download.deepseek.com. The installer is unpacked only into a short-lived
//! staging directory and is never run.

use crate::progress::ProgressReporter;
use crate::state::{data_root, ensure_layout, AppState};
use crate::util::{atomic_write, new_id, now_iso};
use base64::{engine::general_purpose::STANDARD as BASE64, Engine as _};
use reqwest::header::{CONTENT_RANGE, RANGE};
use reqwest::blocking::Client;
use reqwest::StatusCode;
use serde::{Deserialize, Serialize};
use std::fs::{self, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};
#[cfg(windows)]
use std::os::windows::process::CommandExt;

const OFFICIAL_FEED_URL: &str = "https://download.deepseek.com/dsh-desk/feeds/win-x64/stable.yml";
const ARCHIVE_MANIFEST_URLS: &[&str] = &[
    "https://raw.githubusercontent.com/VioletYu915/dsh-desktop-history/main/links.json",
    "https://fastly.jsdelivr.net/gh/VioletYu915/dsh-desktop-history@main/links.json",
    "https://cdn.jsdelivr.net/gh/VioletYu915/dsh-desktop-history@main/links.json",
];
const CATALOG_CACHE_FILE: &str = "official-versions.json";
const CHUNK_BYTES: u64 = 512 * 1024;
const READ_BUFFER_BYTES: usize = 64 * 1024;
const MAX_CONSECUTIVE_FAILURES: u32 = 5;
const MIN_INSTALLER_BYTES: u64 = 1024 * 1024;
const MAX_INSTALLER_BYTES: u64 = 4 * 1024 * 1024 * 1024;
const SEVEN_ZIP: &[u8] = include_bytes!("../resources/7zr.exe");

/// A verified official installer unpacked into a private staging directory.
/// The creator of this value owns `extracted_dir` and must remove it when the
/// instance copy has completed (or failed).
pub struct OfficialRuntime {
    pub version: String,
    pub extracted_dir: PathBuf,
    pub runtime_exe: PathBuf,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OfficialVersion {
    pub version: String,
    /// `stable` / `beta` / `alpha` from the upstream channel description.
    pub channel: String,
    /// `official-feed` for the current release, `community-archive` for older links.
    pub source: String,
    pub url: String,
    pub file_name: String,
    pub size: u64,
    /// Official SHA-512 (base64). Empty for archive entries that do not publish it.
    #[serde(default)]
    pub sha512: String,
    #[serde(default)]
    pub release_date: String,
    pub latest: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OfficialCatalog {
    pub schema_version: u32,
    pub fetched_at: String,
    /// Only the DeepSeek official feed can designate the current latest release.
    pub latest_version: Option<String>,
    pub versions: Vec<OfficialVersion>,
    pub warnings: Vec<String>,
}

#[derive(Debug, Deserialize)]
struct FeedDocument {
    version: String,
    #[serde(default)]
    files: Vec<FeedFile>,
    #[serde(default)]
    path: Option<String>,
    #[serde(default)]
    sha512: Option<String>,
    #[serde(default)]
    release_date: Option<String>,
}

#[derive(Debug, Deserialize)]
struct FeedFile {
    #[serde(default)]
    url: Option<String>,
    #[serde(default)]
    size: Option<u64>,
    #[serde(default)]
    sha512: Option<String>,
}

#[derive(Debug, Deserialize)]
struct ArchiveManifest {
    #[serde(default)]
    links: Vec<ArchiveLink>,
}

#[derive(Debug, Deserialize)]
struct ArchiveLink {
    #[serde(default)]
    version: String,
    #[serde(default)]
    platform: String,
    #[serde(default)]
    channel: String,
    #[serde(default)]
    url: String,
    #[serde(default)]
    size: u64,
    #[serde(default)]
    last_modified: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Receipt {
    version: String,
    file_name: String,
    size: u64,
    sha512: String,
    sha512_hex: String,
    verified_at: String,
    source_url: String,
}

fn probe_client() -> Result<Client, String> {
    Client::builder()
        .timeout(Duration::from_secs(30))
        .connect_timeout(Duration::from_secs(12))
        .user_agent(concat!("Qianmian-DSH/", env!("CARGO_PKG_VERSION")))
        .build()
        .map_err(|e| format!("无法创建官网连接：{e}"))
}

fn transfer_client() -> Result<Client, String> {
    Client::builder()
        .timeout(Duration::from_secs(30))
        .connect_timeout(Duration::from_secs(12))
        .user_agent(concat!("Qianmian-DSH/", env!("CARGO_PKG_VERSION")))
        .build()
        .map_err(|e| format!("无法创建官网下载连接：{e}"))
}

fn valid_release_version(version: &str) -> bool {
    let version = version.trim();
    if version.is_empty() || version.len() > 64 || !version.is_ascii() {
        return false;
    }
    let (core, suffix) = match version.split_once('-') {
        Some((core, suffix)) => (core, Some(suffix)),
        None => (version, None),
    };
    if core.split('.').count() != 3
        || !core.split('.').all(|part| {
            !part.is_empty()
                && part.len() <= 8
                && part.chars().all(|c| c.is_ascii_digit())
                && (part == "0" || !part.starts_with('0'))
        })
    {
        return false;
    }
    match suffix {
        None => true,
        Some(suffix) => {
            !suffix.is_empty()
                && suffix
                    .split('.')
                    .all(|part| !part.is_empty() && part.chars().all(|c| c.is_ascii_alphanumeric() || c == '-'))
        }
    }
}

fn expected_installer_name(version: &str) -> String {
    format!("deepseek-harness-{version}-win-x64.exe")
}

/// Accepts only the exact Windows x64 installer for `version` on DeepSeek's
/// own CDN. No redirect target, mirror, or lookalike host is ever followed as
/// an installer source.
fn official_asset_url(version: &str, value: &str) -> Option<String> {
    let parsed = reqwest::Url::parse(value.trim()).ok()?;
    if parsed.scheme() != "https"
        || parsed.host_str()?.to_ascii_lowercase() != "download.deepseek.com"
        || parsed.port().is_some()
        || parsed.query().is_some()
        || parsed.fragment().is_some()
    {
        return None;
    }
    let file_name = parsed.path_segments()?.last()?;
    if file_name != expected_installer_name(version) {
        return None;
    }
    Some(parsed.to_string())
}

fn valid_installer_size(size: u64) -> bool {
    (MIN_INSTALLER_BYTES..=MAX_INSTALLER_BYTES).contains(&size)
}

fn valid_sha512(value: &str) -> bool {
    BASE64.decode(value.trim()).map(|bytes| bytes.len() == 64).unwrap_or(false)
}

fn clean_release_date(value: &str) -> String {
    value.chars().filter(|c| c.is_ascii_alphanumeric() || "-: .T".contains(*c)).take(48).collect()
}

fn fetch_official_feed(client: &Client) -> Result<OfficialVersion, String> {
    let response = client
        .get(OFFICIAL_FEED_URL)
        .header("Accept", "application/yaml, text/yaml, */*")
        .send()
        .map_err(|e| format!("无法连接 DeepSeek 官方更新源：{e}"))?;
    let status = response.status();
    if !status.is_success() {
        return Err(format!("DeepSeek 官方更新源暂时不可用（HTTP {}）", status.as_u16()));
    }
    let text = response.text().map_err(|e| format!("读取 DeepSeek 官方更新源失败：{e}"))?;
    let feed: FeedDocument = serde_yaml::from_str(&text)
        .map_err(|e| format!("DeepSeek 官方更新源格式无法识别：{e}"))?;
    let version = feed.version.trim().to_ascii_lowercase();
    if !valid_release_version(&version) {
        return Err(format!("DeepSeek 官方更新源返回了异常的版本号：{}", feed.version));
    }
    let file = feed.files.into_iter().next()
        .ok_or_else(|| "DeepSeek 官方更新源没有列出 Windows 安装包".to_string())?;
    let raw_url = file.url.or(feed.path)
        .ok_or_else(|| "DeepSeek 官方更新源缺少安装包下载地址".to_string())?;
    let url = official_asset_url(&version, &raw_url)
        .ok_or_else(|| "DeepSeek 官方更新源返回了非预期的安装包地址".to_string())?;
    let size = file.size.ok_or_else(|| "DeepSeek 官方更新源缺少安装包大小".to_string())?;
    if !valid_installer_size(size) {
        return Err(format!("DeepSeek 官方更新源返回的安装包大小异常（{size} 字节）"));
    }
    let sha512 = file.sha512.or(feed.sha512).unwrap_or_default().trim().to_string();
    if !valid_sha512(&sha512) {
        return Err("DeepSeek 官方更新源没有提供有效的 SHA-512 校验值".to_string());
    }
    Ok(OfficialVersion {
        file_name: expected_installer_name(&version),
        version,
        channel: "stable".to_string(),
        source: "official-feed".to_string(),
        url,
        size,
        sha512,
        release_date: feed.release_date.as_deref().map(clean_release_date).unwrap_or_default(),
        latest: true,
    })
}

/// The history archive is a convenience index, not a trust anchor. Every link
/// is still required to be the exact installer on download.deepseek.com.
fn fetch_archive_versions(client: &Client) -> Result<Vec<OfficialVersion>, String> {
    let mut failures = Vec::new();
    let mut manifest = None;
    for url in ARCHIVE_MANIFEST_URLS {
        match client.get(*url).header("Accept", "application/json").send() {
            Ok(response) if response.status().is_success() => {
                match response.json::<ArchiveManifest>() {
                    Ok(parsed) => {
                        manifest = Some(parsed);
                        break;
                    }
                    Err(error) => failures.push(format!("{}（格式无法识别：{error}）", url)),
                }
            }
            Ok(response) => failures.push(format!("{url}（HTTP {}）", response.status().as_u16())),
            Err(error) => failures.push(format!("{url}（{error}）")),
        }
    }
    let manifest = manifest.ok_or_else(|| format!("无法连接版本归档索引：{}", failures.join("；")))?;
    let mut entries: Vec<OfficialVersion> = Vec::new();
    for link in manifest.links {
        if link.platform.trim().to_ascii_lowercase() != "win-x64" {
            continue;
        }
        let version = link.version.trim().to_ascii_lowercase();
        if !valid_release_version(&version) || !valid_installer_size(link.size) {
            continue;
        }
        let Some(url) = official_asset_url(&version, &link.url) else {
            continue;
        };
        let channel = match link.channel.trim().to_ascii_lowercase().as_str() {
            "stable" => "stable",
            "beta" => "beta",
            "alpha" => "alpha",
            _ => "archive",
        };
        let entry = OfficialVersion {
            file_name: expected_installer_name(&version),
            version,
            channel: channel.to_string(),
            source: "community-archive".to_string(),
            url,
            size: link.size,
            sha512: String::new(),
            release_date: clean_release_date(&link.last_modified),
            latest: false,
        };
        if let Some(existing) = entries.iter_mut().find(|item| item.version == entry.version) {
            if existing.channel != "stable" && entry.channel == "stable" {
                *existing = entry;
            }
        } else {
            entries.push(entry);
        }
    }
    Ok(entries)
}

fn fetch_catalog_online() -> Result<OfficialCatalog, String> {
    let client = probe_client()?;
    let mut warnings = Vec::new();
    let mut versions = Vec::new();
    let mut latest_version = None;
    match fetch_official_feed(&client) {
        Ok(asset) => {
            latest_version = Some(asset.version.clone());
            versions.push(asset);
        }
        Err(error) => warnings.push(format!("官方更新源：{error}")),
    }
    match fetch_archive_versions(&client) {
        Ok(entries) => {
            for entry in entries {
                if !versions.iter().any(|existing| existing.version == entry.version) {
                    versions.push(entry);
                }
            }
        }
        Err(error) => warnings.push(format!("历史版本索引：{error}")),
    }
    if versions.is_empty() {
        return Err(format!("暂时无法取得可用的 DSH Windows 版本（{}）", warnings.join("；")));
    }
    Ok(OfficialCatalog {
        schema_version: 1,
        fetched_at: now_iso(),
        latest_version,
        versions,
        warnings,
    })
}

fn catalog_cache_path(downloads: &Path) -> PathBuf {
    downloads.join(CATALOG_CACHE_FILE)
}

fn read_cached_catalog(downloads: &Path) -> Option<OfficialCatalog> {
    let raw = fs::read_to_string(catalog_cache_path(downloads)).ok()?;
    let catalog: OfficialCatalog = serde_json::from_str(&raw).ok()?;
    (catalog.schema_version == 1 && !catalog.versions.is_empty()).then_some(catalog)
}

fn write_cached_catalog(downloads: &Path, catalog: &OfficialCatalog) -> Result<(), String> {
    let bytes = serde_json::to_vec_pretty(catalog).map_err(|e| format!("无法记录版本列表：{e}"))?;
    atomic_write(&catalog_cache_path(downloads), &bytes)
}

/// Lists selectable official Windows releases for the creation wizard. A
/// successful refresh replaces the local snapshot; when offline the snapshot
/// is shown with an explicit warning instead of silently pretending it is live.
pub fn list_official_versions(state: &AppState) -> Result<OfficialCatalog, String> {
    let cfg = state.config();
    ensure_layout(&cfg)?;
    let downloads = data_root(&cfg).join("downloads");
    fs::create_dir_all(&downloads).map_err(|e| format!("无法创建下载目录：{e}"))?;
    let cached = read_cached_catalog(&downloads);
    match fetch_catalog_online() {
        Ok(catalog) => {
            write_cached_catalog(&downloads, &catalog)?;
            Ok(catalog)
        }
        Err(error) => {
            if let Some(mut catalog) = cached {
                catalog.warnings.push(format!("在线刷新失败，当前显示上次保存的版本列表：{error}"));
                Ok(catalog)
            } else {
                Err(error)
            }
        }
    }
}

fn parse_content_range(value: &str) -> Option<(u64, u64, u64)> {
    let value = value.trim();
    let rest = value.strip_prefix("bytes ")?;
    let (range, total) = rest.split_once('/')?;
    let (start, end) = range.split_once('-')?;
    Some((start.parse().ok()?, end.parse().ok()?, total.parse().ok()?))
}

fn receipt_path(downloads: &Path, asset: &OfficialVersion) -> PathBuf {
    downloads.join(format!(".official-{}.verified.json", asset.version))
}

fn installer_path(downloads: &Path, asset: &OfficialVersion) -> PathBuf {
    downloads.join(&asset.file_name)
}

fn read_verified_receipt(downloads: &Path, asset: &OfficialVersion) -> Option<(Receipt, PathBuf)> {
    let raw = fs::read_to_string(receipt_path(downloads, asset)).ok()?;
    let receipt: Receipt = serde_json::from_str(&raw).ok()?;
    let installer = installer_path(downloads, asset);
    if receipt.version == asset.version
        && receipt.file_name == asset.file_name
        && receipt.size == asset.size
        && receipt.source_url == asset.url
        && valid_sha512(&receipt.sha512)
        && receipt.sha512_hex.len() == 128
        && receipt.sha512_hex.chars().all(|c| c.is_ascii_hexdigit())
        && (asset.sha512.is_empty() || receipt.sha512 == asset.sha512)
        && installer.is_file()
        && fs::metadata(&installer).ok()?.len() == asset.size
    {
        Some((receipt, installer))
    } else {
        None
    }
}

fn mb(bytes: u64) -> f64 {
    bytes as f64 / (1024.0 * 1024.0)
}

fn download_error(downloaded: u64, reason: impl AsRef<str>) -> String {
    format!(
        "官网下载中断：{}。已保留 {:.1} MB 的临时文件，重新点击「安装实例」会从断点继续。",
        reason.as_ref(),
        mb(downloaded)
    )
}

/// Streams the official installer into a resumable `.part` file. Completed
/// bytes are verified by size and SHA-512 before the file becomes cache-valid.
fn download_installer(asset: &OfficialVersion, downloads: &Path, progress: &ProgressReporter) -> Result<(PathBuf, Receipt), String> {
    let partial = downloads.join(format!(".official-{}-{}.part", asset.version, asset.size));
    let mut out = OpenOptions::new()
        .create(true)
        .append(true)
        .open(&partial)
        .map_err(|e| format!("无法创建官网安装包临时文件：{e}"))?;
    let mut downloaded = out.metadata().map_err(|e| format!("无法读取下载临时文件：{e}"))?.len();
    if downloaded > asset.size {
        out.set_len(0).map_err(|e| format!("无法重置异常下载进度：{e}"))?;
        downloaded = 0;
    }
    let client = transfer_client()?;
    let mut buffer = vec![0_u8; READ_BUFFER_BYTES];
    let mut failures = 0_u32;
    let mut last_error = String::new();
    let mut last_report = Instant::now();
    let mut report_at = Instant::now();
    let mut report_bytes = 0_u64;

    progress.phase(
        5.0,
        &format!("正在从 DeepSeek 官方 CDN 下载 DSH {}…", asset.version),
        if downloaded > 0 {
            format!("DeepSeek Harness {} · 已从 {:.1} MB 处继续 · 请保持窗口打开", asset.version, mb(downloaded))
        } else {
            format!("DeepSeek Harness {} · 共 {:.1} MB · 下载完成后自动用于本次安装", asset.version, mb(asset.size))
        },
    );

    loop {
        if downloaded >= asset.size {
            break;
        }
        if failures >= MAX_CONSECUTIVE_FAILURES {
            return Err(download_error(
                downloaded,
                format!("连续 {failures} 次没有收到数据（{last_error}）"),
            ));
        }
        let start = downloaded;
        let end = (start + CHUNK_BYTES - 1).min(asset.size - 1);
        let range = format!("bytes={start}-{end}");
        let mut response = match client.get(&asset.url).header(RANGE, &range).send() {
            Ok(response) => response,
            Err(error) => {
                failures += 1;
                last_error = error.to_string();
                std::thread::sleep(Duration::from_millis(200 * u64::from(failures)));
                continue;
            }
        };
        if response.status() != StatusCode::PARTIAL_CONTENT {
            return Err(download_error(
                downloaded,
                format!("官网未按预期返回断点内容（HTTP {}）", response.status().as_u16()),
            ));
        }
        let expected_range = response
            .headers()
            .get(CONTENT_RANGE)
            .and_then(|v| v.to_str().ok())
            .and_then(parse_content_range);
        if expected_range != Some((start, end, asset.size)) {
            return Err(download_error(
                downloaded,
                "官网返回的数据区间与请求不一致，可能刚刚发布了新版本，请重新点击安装",
            ));
        }
        let before_this_chunk = downloaded;
        let mut chunk_error: Option<String> = None;
        loop {
            match response.read(&mut buffer) {
                Ok(0) => break,
                Ok(read) => {
                    if downloaded.saturating_add(read as u64) > end + 1 {
                        chunk_error = Some("官网返回的数据超过了请求的区间".to_string());
                        break;
                    }
                    if let Err(error) = out.write_all(&buffer[..read]) {
                        return Err(format!("写入官网安装包临时文件失败：{error}"));
                    }
                    downloaded += read as u64;
                    report_bytes += read as u64;
                    if last_report.elapsed() >= Duration::from_millis(140) || downloaded == asset.size {
                        let elapsed = report_at.elapsed().as_secs_f64().max(0.001);
                        let speed = mb(report_bytes) / elapsed;
                        let percent = 5.0_f32 + (downloaded as f64 / asset.size as f64) as f32 * 22.0;
                        progress.phase(
                            percent,
                            &format!("正在从 DeepSeek 官方 CDN 下载 DSH {}…", asset.version),
                            format!(
                                "DSH {} · {:.1} MB / {:.1} MB · {:.2} MB/s · 下载完成后自动用于本次安装",
                                asset.version,
                                mb(downloaded),
                                mb(asset.size),
                                speed
                            ),
                        );
                        last_report = Instant::now();
                        report_at = Instant::now();
                        report_bytes = 0;
                    }
                    if downloaded > asset.size {
                        return Err(download_error(asset.size, "官网返回的数据超过声明的文件大小"));
                    }
                }
                Err(error) => {
                    chunk_error = Some(error.to_string());
                    break;
                }
            }
        }
        if downloaded > before_this_chunk {
            failures = 0;
        } else {
            failures += 1;
            last_error = chunk_error.unwrap_or_else(|| "连接提前结束".to_string());
            std::thread::sleep(Duration::from_millis(200 * u64::from(failures)));
        }
    }

    out.flush().map_err(|e| format!("刷新官网安装包临时文件失败：{e}"))?;
    drop(out);
    progress.phase(28.0, "正在校验官网安装包…", format!("DSH {} · 正在核对大小并计算 SHA-512", asset.version));
    let actual_size = fs::metadata(&partial).map_err(|e| format!("无法读取下载结果：{e}"))?.len();
    if actual_size != asset.size {
        let _ = fs::remove_file(&partial);
        return Err(format!(
            "DSH {} 下载完成后的文件大小（{actual_size} 字节）与版本清单声明（{} 字节）不一致，临时文件已删除，请重新安装。",
            asset.version, asset.size
        ));
    }
    let (sha512, sha512_hex) = crate::util::sha512_file(&partial)?;
    if !asset.sha512.is_empty() && sha512 != asset.sha512 {
        let _ = fs::remove_file(&partial);
        return Err(format!("DSH {} 的 SHA-512 校验失败，本次下载文件已删除，请重试。", asset.version));
    }
    let final_path = installer_path(downloads, asset);
    if final_path.exists() {
        fs::remove_file(&final_path).map_err(|e| format!("无法替换旧的安装包缓存：{e}"))?;
    }
    fs::rename(&partial, &final_path).map_err(|e| format!("无法保存校验后的官网安装包：{e}"))?;
    let receipt = Receipt {
        version: asset.version.clone(),
        file_name: asset.file_name.clone(),
        size: asset.size,
        sha512,
        sha512_hex,
        verified_at: now_iso(),
        source_url: asset.url.clone(),
    };
    let bytes = serde_json::to_vec_pretty(&receipt).map_err(|e| format!("无法记录安装包校验信息：{e}"))?;
    if let Err(error) = atomic_write(&receipt_path(downloads, asset), &bytes) {
        let _ = fs::remove_file(&final_path);
        return Err(format!("无法保存安装包校验信息：{error}"));
    }
    Ok((final_path, receipt))
}

/// Returns a checked installer, reusing only a cache entry whose bytes still
/// match the recorded SHA-512. Stale or modified cache entries are discarded.
fn acquire_installer(asset: &OfficialVersion, downloads: &Path, progress: &ProgressReporter) -> Result<PathBuf, String> {
    if let Some((receipt, path)) = read_verified_receipt(downloads, asset) {
        progress.phase(4.0, "正在复核本机官方安装包…", format!("发现 DSH {} 的已校验缓存，正在重新核对 SHA-512", asset.version));
        if crate::util::sha512_file(&path).ok().map(|(value, _)| value).as_deref() == Some(receipt.sha512.as_str()) {
            progress.phase(28.0, "官网安装包校验通过", format!("DSH {} · SHA-512 {}", asset.version, receipt.sha512_hex));
            return Ok(path);
        }
        let _ = fs::remove_file(receipt_path(downloads, asset));
        let _ = fs::remove_file(&path);
    }
    download_installer(asset, downloads, progress).map(|(path, receipt)| {
        progress.phase(29.0, "官网安装包校验通过", format!("DSH {} · SHA-512 {}", asset.version, receipt.sha512_hex));
        path
    })
}

fn ensure_extractor(downloads: &Path) -> Result<PathBuf, String> {
    let tools = downloads.join(".tools");
    fs::create_dir_all(&tools).map_err(|e| format!("无法创建解包工具目录：{e}"))?;
    let target = tools.join("qianmian-7zr.exe");
    let valid = target.is_file()
        && fs::metadata(&target).map(|m| m.len() == SEVEN_ZIP.len() as u64).unwrap_or(false)
        && fs::read(&target).ok().as_deref() == Some(SEVEN_ZIP);
    if !valid {
        atomic_write(&target, SEVEN_ZIP).map_err(|e| format!("无法准备内置解包工具：{e}"))?;
        let actual = fs::read(&target).map_err(|e| format!("无法核对解包工具：{e}"))?;
        if actual.as_slice() != SEVEN_ZIP {
            let _ = fs::remove_file(&target);
            return Err("内置解包工具完整性校验失败，已停止安装。".to_string());
        }
    }
    Ok(target)
}

fn find_bundle_runtime(dir: &Path) -> Option<PathBuf> {
    let mut candidates: Vec<(u8, u64, PathBuf)> = fs::read_dir(dir)
        .ok()?
        .flatten()
        .filter_map(|entry| {
            let path = entry.path();
            if !path.is_file() || !path.extension().and_then(|s| s.to_str()).map(|s| s.eq_ignore_ascii_case("exe")).unwrap_or(false) {
                return None;
            }
            let name = entry.file_name().to_string_lossy().to_lowercase();
            if ["uninstall", "uninst", "update", "setup", "helper", "crash", "elevate"].iter().any(|x| name.contains(x)) {
                return None;
            }
            let score = if name.contains("dsh") || name.contains("deepseek") || name.contains("harness") { 2 } else { 1 };
            Some((score, entry.metadata().ok().map(|m| m.len()).unwrap_or(0), path))
        })
        .collect();
    candidates.sort_by(|a, b| b.0.cmp(&a.0).then(b.1.cmp(&a.1)));
    candidates.into_iter().next().map(|x| x.2)
}

fn quiet_command(program: &Path) -> Command {
    let mut command = Command::new(program);
    #[cfg(windows)]
    {
        command.creation_flags(0x08000000);
    }
    command
}

/// Resolves the requested official Windows release (empty or `latest` means
/// the current release from DeepSeek's feed), downloads/verifies it when
/// needed, and unpacks its payload for a single instance creation. The caller
/// owns the returned staging directory and must delete it after copying.
pub fn prepare_official_runtime(state: &AppState, requested_version: &str, progress: &ProgressReporter) -> Result<OfficialRuntime, String> {
    let _official_guard = state.try_lock("official-runtime-prepare", "获取官方 DSH")?;
    let cfg = state.config();
    ensure_layout(&cfg)?;
    let downloads = data_root(&cfg).join("downloads");
    fs::create_dir_all(&downloads).map_err(|e| format!("无法创建临时下载目录：{e}"))?;

    let requested = requested_version.trim().to_ascii_lowercase();
    if !requested.is_empty() && requested != "latest" && !valid_release_version(&requested) {
        return Err(format!("所选 DSH 版本号无效：{requested_version}"));
    }
    let cached_before = read_cached_catalog(&downloads);
    progress.working("正在确认官方 DSH 版本…", "正在读取 DeepSeek 官方更新源并核对可用版本");
    let (catalog, used_snapshot) = match fetch_catalog_online() {
        Ok(catalog) => {
            let _ = write_cached_catalog(&downloads, &catalog);
            (catalog, false)
        }
        Err(error) => match cached_before.clone() {
            Some(mut snapshot) => {
                snapshot.warnings.push(format!("在线刷新失败：{error}"));
                (snapshot, true)
            }
            None => return Err(error),
        },
    };
    let asset = if requested.is_empty() || requested == "latest" {
        let latest = catalog.latest_version.as_deref()
            .ok_or_else(|| "DeepSeek 官方更新源暂时无法确认当前最新版，请刷新版本列表后明确选择一个版本。".to_string())?;
        catalog.versions.iter().find(|item| item.version == latest).cloned()
            .ok_or_else(|| "版本列表中没有找到官方更新源标记的最新版，请刷新后重试。".to_string())?
    } else {
        catalog.versions.iter().find(|item| item.version == requested)
            .or_else(|| cached_before.as_ref().and_then(|snapshot| snapshot.versions.iter().find(|item| item.version == requested)))
            .cloned()
            .ok_or_else(|| format!("所选 DSH {} 已不在可用版本列表中，请刷新版本列表后重选。", requested))?
    };
    let source_label = if asset.source == "official-feed" {
        "DeepSeek 官方更新源"
    } else {
        "社区归档索引（链接已核对为 DeepSeek 官方 CDN）"
    };
    progress.phase(
        3.0,
        if asset.latest { "已选定当前最新 DSH" } else { "已选定官方 DSH 版本" },
        format!(
            "DeepSeek Harness {} · {:.1} MB{} · 来源：{}{}",
            asset.version,
            mb(asset.size),
            if asset.release_date.is_empty() { String::new() } else { format!(" · {}", asset.release_date) },
            source_label,
            if used_snapshot { " · 本次使用本机版本快照" } else { "" }
        ),
    );
    let installer = acquire_installer(&asset, &downloads, progress)?;

    let extractor = ensure_extractor(&downloads)?;
    let staging_root = downloads.join(".staging");
    fs::create_dir_all(&staging_root).map_err(|e| format!("无法创建临时解包目录：{e}"))?;
    let staging = staging_root.join(format!("official-{}-{}", asset.version, new_id()));
    fs::create_dir_all(&staging).map_err(|e| format!("无法准备临时解包目录：{e}"))?;

    progress.phase(31.0, &format!("正在解包 DSH {} 官方安装包…", asset.version), "仅解压到实例准备目录，不会运行官方安装程序，也不会改动本机 DSH");
    let output_arg = format!("-o{}", staging.to_string_lossy());
    let output = match quiet_command(&extractor)
        .args(["x", output_arg.as_str(), "-y", "-bd", "-bso0", "-bsp0"])
        .arg(&installer)
        .current_dir(&staging)
        .output()
    {
        Ok(output) => output,
        Err(error) => {
            let _ = fs::remove_dir_all(&staging);
            return Err(format!("无法启动内置解包工具：{error}"));
        }
    };
    if !output.status.success() {
        let _ = fs::remove_dir_all(&staging);
        let stderr = String::from_utf8_lossy(&output.stderr);
        let detail = stderr.trim().chars().take(240).collect::<String>();
        return Err(format!("解包官网安装包失败（{}）。{}", output.status, if detail.is_empty() { "安装包未取得可运行目录。".to_string() } else { detail }));
    }
    let Some(runtime_exe) = find_bundle_runtime(&staging) else {
        let _ = fs::remove_dir_all(&staging);
        return Err("官网安装包已解压，但未找到 DeepSeek Harness 主程序。".to_string());
    };
    progress.phase(
        36.0,
        "所选 DSH 已就绪",
        format!("DeepSeek Harness {} · 校验与解包完成，正在准备独立实例", asset.version),
    );
    Ok(OfficialRuntime { version: asset.version, extracted_dir: staging, runtime_exe })
}
