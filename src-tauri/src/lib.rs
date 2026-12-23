mod backup;
mod download;
mod instance;
mod models;
mod official;
mod progress;
mod recycle;
mod state;
mod util;

use models::{ActionResult, BackupMeta, Config, Dashboard, DownloadTask, Instance, ReleaseInfo};
use state::{config_file, data_root, ensure_layout, AppState};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tauri::{Emitter, Manager, WindowEvent};

type R<T> = Result<T, String>;
const BACKUP_OPERATION_LOCK: &str = "@backup-operation";

fn task_progress(app: &tauri::AppHandle, operation: &str) -> progress::ProgressReporter {
    let events = app.clone();
    let sink: progress::ProgressSink = Arc::new(move |payload| {
        // Progress is advisory: a closed window must never turn a successful operation into a failure.
        let _ = events.emit("task-progress", payload);
    });
    progress::ProgressReporter::new(operation, sink)
}

async fn run_blocking<T: Send + 'static>(task: impl FnOnce() -> R<T> + Send + 'static) -> R<T> {
    tauri::async_runtime::spawn_blocking(task)
        .await
        .map_err(|e| format!("后台任务未能完成：{e}"))?
}

#[tauri::command]
fn get_dashboard(state: tauri::State<'_, AppState>) -> Dashboard {
    let cfg = state.config();
    let instances = instance::list_instances(&cfg);
    Dashboard { app_version: env!("CARGO_PKG_VERSION").into(), running_count: instances.iter().filter(|i| i.status == "running").count(), config: cfg, instances, config_file: config_file().to_string_lossy().to_string() }
}

#[tauri::command]
fn get_instance(state: tauri::State<'_, AppState>, id: String) -> R<Instance> { instance::get_instance(&state.config(), &id) }

#[tauri::command]
async fn create_instance(app: tauri::AppHandle, state: tauri::State<'_, AppState>, input: instance::CreateInput) -> R<Instance> {
    let state = state.inner().clone();
    let progress = task_progress(&app, "create_instance");
    run_blocking(move || instance::create_instance(&app, &state, input, &progress)).await
}

#[tauri::command]
async fn update_instance(state: tauri::State<'_, AppState>, id: String, name: String, workspace: String) -> R<Instance> {
    let state = state.inner().clone();
    run_blocking(move || instance::update_instance(&state, &id, name, workspace)).await
}

#[tauri::command]
async fn start_instance(app: tauri::AppHandle, state: tauri::State<'_, AppState>, id: String) -> R<Instance> {
    let state = state.inner().clone();
    let progress = task_progress(&app, "start_instance");
    run_blocking(move || instance::start_instance(&state, &id, &progress)).await
}

#[tauri::command]
async fn stop_instance(app: tauri::AppHandle, state: tauri::State<'_, AppState>, id: String) -> R<Instance> {
    let state = state.inner().clone();
    let progress = task_progress(&app, "stop_instance");
    run_blocking(move || instance::stop_instance(&state, &id, &progress)).await
}

#[tauri::command]
async fn delete_instance(app: tauri::AppHandle, state: tauri::State<'_, AppState>, id: String) -> R<ActionResult> {
    let state = state.inner().clone();
    let progress = task_progress(&app, "delete_instance");
    run_blocking(move || instance::delete_instance(&state, &id, &progress)).await
}

#[tauri::command]
async fn duplicate_instance(app: tauri::AppHandle, state: tauri::State<'_, AppState>, id: String) -> R<Instance> {
    let state = state.inner().clone();
    let progress = task_progress(&app, "duplicate_instance");
    run_blocking(move || instance::duplicate_instance(&state, &id, &progress)).await
}

#[tauri::command]
async fn pick_folder(title: String) -> R<Option<String>> {
    run_blocking(move || {
        let dialog = rfd::FileDialog::new().set_title(&title);
        Ok(dialog.pick_folder().map(|p| util::normalize_path(&p)))
    }).await
}

#[tauri::command]
async fn pick_file(title: String, filters: Vec<Vec<String>>) -> R<Option<String>> {
    run_blocking(move || {
        let mut dialog = rfd::FileDialog::new().set_title(&title);
        // The renderer sends friendly filter groups; the backend only accepts an extension whitelist.
        let mut exts: Vec<String> = Vec::new();
        for group in filters { for ext in group { if ext.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') && ext.len() <= 12 { exts.push(ext); } } }
        let refs: Vec<&str> = exts.iter().map(String::as_str).collect();
        if !refs.is_empty() { dialog = dialog.add_filter("支持的文件", &refs); }
        Ok(dialog.pick_file().map(|p| util::normalize_path(&p)))
    }).await
}

#[tauri::command]
fn set_config(state: tauri::State<'_, AppState>, next: Config) -> R<Config> {
    let _guard = state.try_lock("global", "设置")?;
    let mut cfg = next;
    cfg.data_root = util::normalize_path(Path::new(cfg.data_root.trim()));
    if !Path::new(&cfg.data_root).is_absolute() { return Err("存储位置必须是绝对路径。".into()); }
    let feed = cfg.download_feed.trim().to_string();
    if !feed.starts_with("https://") { return Err("版本源必须使用 HTTPS。".into()); }
    cfg.download_feed = feed;
    let installer = cfg.installer_url.trim().to_string();
    if !installer.starts_with("https://") { return Err("官方安装包地址必须使用 HTTPS。".into()); }
    cfg.installer_url = installer;
    cfg.channel = cfg.channel.trim().to_string();
    if cfg.channel.is_empty() || !cfg.channel.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_') { return Err("通道名只能包含字母、数字、连字符和下划线。".into()); }
    if cfg.stop_timeout_seconds < 2 || cfg.stop_timeout_seconds > 120 { return Err("停止等待时间必须在 2–120 秒之间。".into()); }
    if cfg.launch_args.len() > 32 || cfg.launch_args.iter().any(|a| a.len() > 1000 || a.contains('\0')) { return Err("启动参数数量或长度超出限制。".into()); }
    // Changing storage location is a migration, not a config write. This command only persists non-path settings.
    let old = state.config();
    if !util::same_path(Path::new(&old.data_root), Path::new(&cfg.data_root)) { return Err("请使用「迁移存储位置」来更改数据目录。".into()); }
    state.update_config(cfg.clone())?;
    Ok(cfg)
}

#[tauri::command]
async fn migrate_storage(app: tauri::AppHandle, state: tauri::State<'_, AppState>, new_root: String) -> R<String> {
    let state = state.inner().clone();
    let progress = task_progress(&app, "migrate_storage");
    run_blocking(move || instance::migrate_storage(&state, new_root, &progress)).await
}

#[tauri::command]
async fn get_latest_release(state: tauri::State<'_, AppState>) -> R<ReleaseInfo> {
    let state = state.inner().clone();
    run_blocking(move || download::latest_release(&state)).await
}

#[tauri::command]
async fn list_github_releases(state: tauri::State<'_, AppState>) -> R<Vec<ReleaseInfo>> {
    let state = state.inner().clone();
    run_blocking(move || download::github_releases(&state.config())).await
}

#[tauri::command]
async fn pump_download(state: tauri::State<'_, AppState>) -> R<DownloadTask> {
    let state = state.inner().clone();
    run_blocking(move || download::pump_download(&state)).await
}

#[tauri::command]
async fn prepare_local_source(state: tauri::State<'_, AppState>, path: String) -> R<String> {
    let state = state.inner().clone();
    run_blocking(move || {
        let (exe, _) = download::prepare_local_source(&state, Path::new(&path))?;
        Ok(util::normalize_path(&exe))
    }).await
}

#[tauri::command]
async fn list_downloaded_versions(state: tauri::State<'_, AppState>) -> R<Vec<ReleaseInfo>> {
    let state = state.inner().clone();
    run_blocking(move || download::downloaded_versions(&state)).await
}

#[tauri::command]
async fn list_downloads(state: tauri::State<'_, AppState>) -> R<Vec<DownloadTask>> {
    let state = state.inner().clone();
    run_blocking(move || Ok(download::list_downloads(&state))).await
}

#[tauri::command]
async fn start_latest_download(state: tauri::State<'_, AppState>) -> R<DownloadTask> {
    let state = state.inner().clone();
    run_blocking(move || download::start_latest_download(&state)).await
}

#[tauri::command]
async fn pause_download(state: tauri::State<'_, AppState>, id: String) -> R<DownloadTask> {
    let state = state.inner().clone();
    run_blocking(move || download::pause_download(&state, &id)).await
}

#[tauri::command]
async fn resume_download(state: tauri::State<'_, AppState>, id: String) -> R<DownloadTask> {
    let state = state.inner().clone();
    run_blocking(move || download::resume_download(&state, &id)).await
}

#[tauri::command]
async fn delete_download(state: tauri::State<'_, AppState>, id: String) -> R<()> {
    let state = state.inner().clone();
    run_blocking(move || download::delete_download(&state, &id)).await
}

#[tauri::command]
async fn create_backup(app: tauri::AppHandle, state: tauri::State<'_, AppState>, instance_id: String, kind: String, note: Option<String>) -> R<BackupMeta> {
    let state = state.inner().clone();
    let progress = task_progress(&app, "create_backup");
    run_blocking(move || {
        let _guard = state.try_lock(BACKUP_OPERATION_LOCK, "备份与恢复")?;
        backup::create_backup_with_progress(&state, &instance_id, &kind, note.as_deref().unwrap_or(""), &progress)
    }).await
}

#[tauri::command]
fn list_backups(state: tauri::State<'_, AppState>) -> Vec<BackupMeta> { backup::list_backups(&state) }

#[tauri::command]
async fn restore_backup(app: tauri::AppHandle, state: tauri::State<'_, AppState>, backup_id: String, new_instance: bool) -> R<ActionResult> {
    let state = state.inner().clone();
    let progress = task_progress(&app, "restore_backup");
    run_blocking(move || {
        let _guard = state.try_lock(BACKUP_OPERATION_LOCK, "备份与恢复")?;
        backup::restore_backup_with_progress(&state, &backup_id, new_instance, &progress)
    }).await
}

#[tauri::command]
async fn delete_backup(state: tauri::State<'_, AppState>, backup_id: String) -> R<()> {
    let state = state.inner().clone();
    run_blocking(move || {
        let _guard = state.try_lock(BACKUP_OPERATION_LOCK, "备份与恢复")?;
        backup::delete_backup(&state, &backup_id)
    }).await
}

#[tauri::command]
async fn export_backup(state: tauri::State<'_, AppState>, backup_id: String) -> R<Option<String>> {
    let state = state.inner().clone();
    run_blocking(move || {
        let _guard = state.try_lock(BACKUP_OPERATION_LOCK, "备份与恢复")?;
        if backup_id.is_empty() || backup_id.contains(['/', '\\', '.']) { return Err("备份标识无效。".into()); }
        let src = data_root(&state.config()).join("backups").join(format!("{backup_id}.zip"));
        if !src.is_file() { return Err("备份文件不存在。".into()); }
        let Some(dst) = rfd::FileDialog::new().set_title("导出备份包").add_filter("千面 DSH 备份", &["zip"]).set_file_name(format!("{backup_id}.zip")).save_file() else { return Ok(None); };
        let dst = if dst.extension().is_none() { dst.with_extension("zip") } else { dst };
        fs::copy(&src, &dst).map_err(|e| format!("导出失败：{e}"))?;
        Ok(Some(util::normalize_path(&dst)))
    }).await
}

#[tauri::command]
async fn import_backup(app: tauri::AppHandle, state: tauri::State<'_, AppState>, source_zip: String) -> R<BackupMeta> {
    let state = state.inner().clone();
    let progress = task_progress(&app, "import_backup");
    run_blocking(move || {
        let _guard = state.try_lock(BACKUP_OPERATION_LOCK, "备份与恢复")?;
        backup::import_backup_with_progress(&state, Path::new(&source_zip), &progress)
    }).await
}

#[tauri::command]
async fn read_logs(state: tauri::State<'_, AppState>, instance_id: String, lines: Option<usize>) -> R<String> {
    let state = state.inner().clone();
    run_blocking(move || {
        let cfg = state.config();
        let path = if instance_id == "launcher" { return read_log_tail(&data_root(&cfg).join("logs"), lines.unwrap_or(200).min(2000)); } else {
            let item = instance::get_instance(&cfg, &instance_id)?;
            PathBuf::from(item.logs_path).join("runtime.log")
        };
        read_log_tail(&path, lines.unwrap_or(240).min(2000))
    }).await
}

fn read_log_tail(path: &Path, max_lines: usize) -> R<String> {
    if !path.is_file() {
        // Launcher logs are daily-rotated; choose newest file in the directory.
        if path.is_dir() {
            if let Some(latest) = fs::read_dir(path).ok().and_then(|it| it.flatten().filter(|e| e.path().is_file()).max_by_key(|e| e.metadata().and_then(|m| m.modified()).ok())) {
                return read_log_tail(&latest.path(), max_lines);
            }
        }
        return Ok(String::new());
    }
    let meta = fs::metadata(path).map_err(|e| e.to_string())?;
    if meta.len() > 32 * 1024 * 1024 { return Err("日志文件超过 32 MB，请直接在文件管理器中打开查看。".into()); }
    let text = fs::read_to_string(path).map_err(|e| format!("读取日志失败：{e}"))?;
    let mut tail: Vec<&str> = text.lines().rev().take(max_lines).collect();
    tail.reverse();
    Ok(tail.join("\n"))
}

#[tauri::command]
fn open_instance_folder(state: tauri::State<'_, AppState>, instance_id: String) -> R<()> {
    let cfg = state.config();
    let path = if instance_id == "root" { data_root(&cfg) }
        else if instance_id == "launcher" { config_file().parent().unwrap_or(Path::new(".")).to_path_buf() }
        else if instance_id == "downloads" { download::downloads_dir(&cfg) }
        else if let Some(version) = instance_id.strip_prefix("download:") { download::installed_root(&cfg, version).ok_or("版本标识无效。")? }
        else { PathBuf::from(instance::get_instance(&cfg, &instance_id)?.store_path) };
    fs::create_dir_all(&path).map_err(|e| e.to_string())?;
    std::process::Command::new("explorer.exe").arg(&path).spawn().map_err(|e| e.to_string())?;
    Ok(())
}

pub fn run() {
    let state = AppState::load().expect("无法加载千面 DSH 启动器配置");
    tauri::Builder::default()
        .manage(state)
        .setup(|app| {
            let state = app.state::<AppState>();
            let _ = ensure_layout(&state.config());
            Ok(())
        })
        .on_window_event(|window, event| {
            if let WindowEvent::CloseRequested { .. } = event {
                // Explicit exit is allowed; instances run independently and are never implicitly killed on window close.
                let _ = window.app_handle();
            }
        })
        .invoke_handler(tauri::generate_handler![
            get_dashboard, get_instance, create_instance, update_instance, start_instance, stop_instance, delete_instance, duplicate_instance, pick_folder, pick_file, set_config, migrate_storage, get_latest_release, list_github_releases, list_downloaded_versions, list_downloads, start_latest_download, pump_download, pause_download, resume_download, delete_download, prepare_local_source, create_backup, list_backups, restore_backup, delete_backup, export_backup, import_backup, read_logs, open_instance_folder
        ])
        .run(tauri::generate_context!())
        .expect("启动千面 DSH 失败");
}
