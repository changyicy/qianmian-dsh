//! Instance lifecycle following official DeepSeek Harness EXE semantics.
//!
//! Each instance owns only official isolation inputs (`DSH_HOME` = `<store>/config`,
//! `--user-data-dir` = `<store>/electron`, workspace, logs). The official program
//! tree is installed once per version under `<data_root>/downloads/<version>` and
//! is never copied, patched, or mutated by 千面.

use crate::models::{ActionResult, HistoryEntry, Instance};
use crate::progress::ProgressReporter;
use crate::state::{data_root, ensure_layout, AppState};
use crate::util::*;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::thread;
use std::time::{Duration, Instant};
use tauri::{AppHandle, Emitter};
use std::os::windows::process::CommandExt;

#[derive(Clone, Debug, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateInput {
    pub name: String,
    #[serde(default)]
    pub workspace: String,
    /// Selected downloaded official version (source = "download").
    #[serde(default)]
    pub version: String,
    /// Selected official EXE / installed folder / NSIS installer (source = "official-local").
    #[serde(default)]
    pub runtime_exe: String,
    #[serde(default)]
    pub source: String,
    /// Inherit the machine's official `~/.dsh/profiles/desktop` plugins.
    #[serde(default)]
    pub inherit_plugins: bool,
}

pub fn instances_dir(cfg: &crate::models::Config) -> PathBuf {
    data_root(cfg).join("instances")
}

pub fn store_dir(cfg: &crate::models::Config, id: &str) -> PathBuf {
    instances_dir(cfg).join(id)
}

fn meta_path(store: &Path) -> PathBuf { store.join("instance.json") }

pub fn refresh(instance: &mut Instance, cfg: &crate::models::Config) {
    let store = store_dir(cfg, &instance.id);
    instance.store_path = store.to_string_lossy().to_string();
    instance.config_path = store.join("config").to_string_lossy().to_string();
    instance.data_path = store.join("electron").to_string_lossy().to_string();
    instance.logs_path = store.join("logs").to_string_lossy().to_string();
    instance.plugins_path = store.join("config").join("profiles").join("desktop").to_string_lossy().to_string();
    if let Some(pid) = instance.pid {
        if process_alive(pid) {
            instance.status = "running".into();
        } else {
            instance.pid = None;
            instance.status = if instance.last_error.is_some() { "error".into() } else { "notRunning".into() };
        }
    } else {
        instance.status = if instance.last_error.is_some() { "error".into() } else { "notRunning".into() };
    }
    if instance.status == "notRunning" && instance.last_error.is_none() {
        let logs = store.join("logs").join("runtime.log");
        if let Ok(text) = fs::read_to_string(logs) {
            if text.contains("[launcher] exited") && text.contains("code 0") {
                instance.status = "stopped".into();
            }
        }
    }
}

pub fn load_raw(cfg: &crate::models::Config, id: &str) -> Result<Instance, String> {
    if id.is_empty() || id.contains('/') || id.contains('\\') || id.contains("..") {
        return Err("实例标识无效。".into());
    }
    let text = fs::read_to_string(meta_path(&store_dir(cfg, id))).map_err(|_| "找不到该实例，可能已被删除。".to_string())?;
    serde_json::from_str(&text).map_err(|e| format!("实例元数据损坏：{e}"))
}

fn save_raw(cfg: &crate::models::Config, instance: &Instance) -> Result<(), String> {
    let mut to_save = instance.clone();
    to_save.status.clear();
    to_save.store_path.clear();
    to_save.config_path.clear();
    to_save.plugins_path.clear();
    to_save.data_path.clear();
    to_save.logs_path.clear();
    atomic_write(&meta_path(&store_dir(cfg, &instance.id)), &serde_json::to_vec_pretty(&to_save).map_err(|e| e.to_string())?)
}

pub fn list_instances(cfg: &crate::models::Config) -> Vec<Instance> {
    let mut list = Vec::new();
    if let Ok(entries) = fs::read_dir(instances_dir(cfg)) {
        for entry in entries.flatten() {
            if let Ok(text) = fs::read_to_string(entry.path().join("instance.json")) {
                if let Ok(mut item) = serde_json::from_str::<Instance>(&text) {
                    let was_running = item.pid.map(process_alive).unwrap_or(false);
                    refresh(&mut item, cfg);
                    if was_running && item.status == "running" { item.status = "running".into(); }
                    list.push(item);
                }
            }
        }
    }
    list.sort_by(|a, b| a.created_at.cmp(&b.created_at));
    list
}

pub fn get_instance(cfg: &crate::models::Config, id: &str) -> Result<Instance, String> {
    let mut item = load_raw(cfg, id)?;
    refresh(&mut item, cfg);
    Ok(item)
}

fn note(instance: &mut Instance, action: &str, text: &str) {
    let version = instance.version.clone();
    instance.history.insert(0, HistoryEntry { action: action.into(), version, at: now_iso(), note: text.into() });
    instance.history.truncate(100);
}

fn ensure_unique_name(cfg: &crate::models::Config, name: &str, except: Option<&str>) -> Result<(), String> {
    if list_instances(cfg).iter().any(|i| i.name.eq_ignore_ascii_case(name) && Some(i.id.as_str()) != except) {
        return Err(format!("已有名为「{name}」的实例，请换一个名称。"));
    }
    Ok(())
}

fn ensure_unique_workspace(cfg: &crate::models::Config, path: &Path, except: Option<&str>) -> Result<(), String> {
    if list_instances(cfg).iter().any(|i| Some(i.id.as_str()) != except && same_path(Path::new(&i.workspace), path)) {
        return Err("该工作区已被另一个实例使用；每个实例必须使用不同的工作区目录。".into());
    }
    Ok(())
}

fn prepare_workspace(path: &Path) -> Result<(), String> {
    fs::create_dir_all(path).map_err(|e| format!("无法创建工作区目录：{e}"))?;
    let probe = path.join(".qianmian-write-test");
    fs::write(&probe, b"ok").map_err(|e| format!("工作区不可写：{e}"))?;
    let _ = fs::remove_file(probe);
    Ok(())
}

/// Official installer folders contain .official.json; otherwise infer from the folder name.
fn detect_version(exe: &Path, hint: &str) -> String {
    if let Some(root) = exe.parent() {
        if let Some(receipt) = crate::official::read_receipt(root) {
            if !receipt.version.is_empty() { return receipt.version; }
        }
        if let Some(name) = root.file_name().and_then(|s| s.to_str()) {
            if name.chars().all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-' || c == '_') {
                return name.to_string();
            }
        }
    }
    if !hint.trim().is_empty() { return hint.trim().to_string(); }
    "官方版本".into()
}

pub fn create_instance(app: &AppHandle, state: &AppState, input: CreateInput, progress: &ProgressReporter) -> Result<Instance, String> {
    let cfg = state.config();
    ensure_layout(&cfg)?;
    progress.working("正在创建实例…", "正在准备官方 DSH 程序路径与独立配置…");
    let id = new_id();
    let name = if input.name.trim().is_empty() { format!("实例 {}", &id[..8]) } else { validate_instance_name(&input.name)? };
    ensure_unique_name(&cfg, &name, None)?;
    let from_downloads = input.source.trim() == "download";
    let (runtime, version, source_label) = if from_downloads {
        let version = if input.version.trim().is_empty() {
            crate::download::downloaded_versions(state)?.into_iter().next().map(|r| r.version)
                .ok_or_else(|| "下载管理中没有已安装的官方版本，请先在「下载管理」下载最新版 DSH。".to_string())?
        } else { input.version.trim().to_string() };
        let exe = crate::download::prepare_downloaded_runtime(state, &version)?;
        (exe, version, "download".to_string())
    } else {
        if input.runtime_exe.trim().is_empty() {
            return Err("请选择已安装的官方 DSH 程序，或改用「下载管理」中的已下载版本。".into());
        }
        let (exe, ver) = crate::download::prepare_local_source(state, Path::new(input.runtime_exe.trim()))?;
        let version = detect_version(&exe, &ver);
        (exe, version, "official-local".to_string())
    };
    let store = store_dir(&cfg, &id);
    let result = (|| -> Result<Instance, String> {
        for d in ["config", "electron", "logs", "workspace"] {
            fs::create_dir_all(store.join(d)).map_err(|e| format!("创建实例目录失败：{e}"))?;
        }
        // The official profile is copied verbatim from the machine's official ~/.dsh when requested,
        // otherwise seeded with the official default bundles. No BOM rewrite, no junction, no patching.
        let profile_note = crate::official::prepare_profile(&store.join("config"), input.inherit_plugins, None)?;
        let workspace = if input.workspace.trim().is_empty() { store.join("workspace") } else { PathBuf::from(input.workspace.trim()) };
        ensure_unique_workspace(&cfg, &workspace, None)?;
        prepare_workspace(&workspace)?;
        let mut instance = Instance {
            id: id.clone(),
            name,
            folder: format!("instances\\{id}"),
            version,
            source: source_label,
            runtime_exe: normalize_path(&runtime),
            workspace: normalize_path(&workspace),
            created_at: now_iso(),
            ..Default::default()
        };
        let note = if from_downloads {
            format!("使用下载管理中的官方程序；{profile_note}；配置、会话与工作区独立")
        } else {
            format!("使用选择的官方 DSH 程序；{profile_note}；配置、会话与工作区独立")
        };
        instance.history.push(HistoryEntry { action: "创建实例".into(), version: instance.version.clone(), at: now_iso(), note });
        refresh(&mut instance, &cfg);
        save_raw(&cfg, &instance)?;
        Ok(instance)
    })();
    if result.is_err() { let _ = remove_dir_checked(&instances_dir(&cfg), &store); }
    let mut instance = result?;
    refresh(&mut instance, &cfg);
    let _ = app.emit("instances-changed", ());
    progress.phase(100.0, "实例已创建", "已建立独立的官方配置、会话与工作区。");
    Ok(instance)
}

pub fn update_instance(state: &AppState, id: &str, name: String, workspace: String) -> Result<Instance, String> {
    let cfg = state.config();
    let _guard = state.try_lock(id, "该实例")?;
    let mut instance = load_raw(&cfg, id)?;
    refresh(&mut instance, &cfg);
    if instance.status == "running" { return Err("请先停止该实例，再修改名称。".into()); }
    let new_name = validate_instance_name(&name)?;
    ensure_unique_name(&cfg, &new_name, Some(id))?;
    let new_ws = store_dir(&cfg, id).join("workspace");
    if !workspace.trim().is_empty() && !same_path(Path::new(&workspace), &new_ws) {
        return Err("工作区固定在实例目录的 workspace 中；这里只能修改实例名称。".into());
    }
    let old_ws = PathBuf::from(&instance.workspace);
    if !same_path(&old_ws, &new_ws) && old_ws.starts_with(&store_dir(&cfg, id)) {
        prepare_workspace(&new_ws)?;
        instance.workspace = new_ws.to_string_lossy().to_string();
        note(&mut instance, "修改工作区", &format!("{} → {}", old_ws.display(), new_ws.display()));
    }
    if instance.name != new_name { instance.name = new_name; }
    save_raw(&cfg, &instance)?;
    refresh(&mut instance, &cfg);
    Ok(instance)
}

pub fn load_launch_args(cfg: &crate::models::Config, runtime: &str, workspace: &Path, config_dir: &Path, electron_dir: &Path) -> (Command, Vec<String>) {
    let mut cmd = Command::new(runtime);
    let args = vec![format!("--user-data-dir={}", electron_dir.display())];
    cmd.args(&args);
    for arg in &cfg.launch_args { cmd.arg(arg); }
    cmd.current_dir(workspace);
    // Official isolation inputs only; no environment rewriting of DSH internals.
    for key in ["DSH_HOME", "DSH_PROFILE", "DSH_PROFILE_DIR", "DSH_SESSION_ID", "DSH_SHELL", "DSH_WEB_URL", "DSH_INSTALL_DIR", "DSH_NODE_EXECUTABLE", "DSH_DESKTOP_PNPM_ENTRY", "DSH_DESKTOP_DSH_DIR", "DSH_DESKTOP_PRIMARY_RUNTIME_DIR", "DSH_PRIMARY_RUNTIME", "DSH_SWITCHER_HOME", "QIANMIAN_DSH_HOME", "MNEMON_DATA_DIR", "ELECTRON_RUN_AS_NODE", "NODE_OPTIONS", "NODE_PATH"] {
        cmd.env_remove(key);
    }
    cmd.env("DSH_HOME", config_dir);
    (cmd, args)
}

pub fn start_instance(state: &AppState, id: &str, progress: &ProgressReporter) -> Result<Instance, String> {
    let cfg = state.config();
    let _guard = state.try_lock(id, "该实例")?;
    let mut instance = load_raw(&cfg, id)?;
    refresh(&mut instance, &cfg);
    if instance.status == "running" { return Err("该实例已经在运行。".into()); }
    progress.working("正在启动实例…", format!("正在准备「{}」的运行环境…", instance.name));
    let runtime = PathBuf::from(&instance.runtime_exe);
    if !runtime.is_file() { return Err(format!("官方程序不存在：{}。请重新下载或选择程序。", runtime.display())); }
    let workspace = PathBuf::from(&instance.workspace);
    if !workspace.is_dir() { return Err(format!("工作区目录不存在：{}。请先重新创建该目录。", workspace.display())); }
    let store = store_dir(&cfg, id);
    let _ = fs::create_dir_all(store.join("logs"));
    let cmd_and_args = load_launch_args(&cfg, &instance.runtime_exe, &workspace, &store.join("config"), &store.join("electron"));
    let mut cmd = cmd_and_args.0;
    cmd.creation_flags(0x00000008 | 0x00000200); // DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP
    let log_path = store.join("logs").join("runtime.log");
    let log = fs::OpenOptions::new().create(true).append(true).open(&log_path).map_err(|e| format!("无法打开实例日志：{e}"))?;
    let err_log = log.try_clone().map_err(|e| e.to_string())?;
    cmd.stdin(std::process::Stdio::null()).stdout(std::process::Stdio::from(log)).stderr(std::process::Stdio::from(err_log));
    let mut child = cmd.spawn().map_err(|e| format!("启动失败：{e}"))?;
    let pid = child.id();
    progress.phase(85.0, "正在启动实例…", format!("DSH 进程已创建（PID {pid}），正在登记运行状态…"));
    use std::io::Write;
    if let Ok(mut f) = fs::OpenOptions::new().append(true).open(&log_path) { let _ = writeln!(f, "\n[launcher] started pid {pid} at {} with {:?}", now_iso(), cmd_and_args.1); }
    instance.pid = Some(pid);
    instance.last_started_at = Some(now_iso());
    instance.last_error = None;
    note(&mut instance, "启动", &format!("进程 {pid}"));
    save_raw(&cfg, &instance)?;
    let app_cfg = cfg.clone();
    let id_owned = id.to_string();
    let log_clone = log_path.clone();
    thread::spawn(move || {
        if let Ok(status) = child.wait() {
            let _ = writeln!(fs::OpenOptions::new().append(true).open(&log_clone).unwrap_or_else(|_| fs::File::create(&log_clone).unwrap()), "[launcher] exited pid {pid} status {status} code {:?}", status.code());
            if let Ok(mut latest) = load_raw(&app_cfg, &id_owned) {
                if latest.pid == Some(pid) {
                    latest.pid = None;
                    latest.last_stopped_at = Some(now_iso());
                    let code = status.code().unwrap_or(-1);
                    if code != 0 { latest.last_error = Some(format!("运行时异常退出（退出码 {code}）。请查看日志。")); }
                    else if latest.last_error.is_none() { latest.status = "stopped".into(); }
                    let _ = save_raw(&app_cfg, &latest);
                }
            }
        }
    });
    refresh(&mut instance, &cfg);
    progress.phase(100.0, "实例已启动", format!("「{}」正在运行。", instance.name));
    Ok(instance)
}

pub fn stop_instance(state: &AppState, id: &str, progress: &ProgressReporter) -> Result<Instance, String> {
    let cfg = state.config();
    let _guard = state.try_lock(id, "该实例")?;
    let mut instance = load_raw(&cfg, id)?;
    refresh(&mut instance, &cfg);
    let title = "正在停止实例…";
    progress.working(title, format!("正在请求「{}」安全退出…", instance.name));
    let Some(pid) = instance.pid else {
        instance.pid = None;
        save_raw(&cfg, &instance)?;
        let mut x = instance.clone(); refresh(&mut x, &cfg);
        progress.phase(100.0, "实例已停止", format!("「{}」当前没有运行中的进程。", x.name));
        return Ok(x);
    };
    tail_log(&store_dir(&cfg, id).join("logs"), "runtime", &format!("requesting graceful close for pid {pid}"));
    request_graceful_close(pid);
    let deadline = Instant::now() + Duration::from_secs(cfg.stop_timeout_seconds);
    let mut gentle = true;
    while Instant::now() < deadline {
        if !process_alive(pid) { break; }
        progress.tick(title, &format!("正在等待实例保存数据并退出，最长再等 {} 秒…", cfg.stop_timeout_seconds));
        thread::sleep(Duration::from_millis(200));
    }
    if process_alive(pid) {
        progress.working(title, "实例未在等待时间内退出，正在结束它的进程树…");
        let _ = Command::new("taskkill.exe").args(["/PID", &pid.to_string(), "/T", "/F"]).creation_flags(0x08000000).output();
        gentle = false;
        let hard_deadline = Instant::now() + Duration::from_secs(4);
        while Instant::now() < hard_deadline && process_alive(pid) { thread::sleep(Duration::from_millis(150)); }
    }
    if process_alive(pid) { return Err(format!("未能停止进程 {pid}。它可能仍在保存数据，请稍后重试。")); }
    instance.pid = None;
    instance.last_stopped_at = Some(now_iso());
    note(&mut instance, "停止", if gentle { "已正常退出" } else { "已结束该实例进程树" });
    instance.status = "stopped".into();
    save_raw(&cfg, &instance)?;
    let mut x = instance; refresh(&mut x, &cfg);
    progress.phase(100.0, "实例已停止", format!("「{}」已安全退出。", x.name));
    Ok(x)
}

pub fn delete_instance(state: &AppState, id: &str, progress: &ProgressReporter) -> Result<ActionResult, String> {
    let cfg = state.config();
    let _guard = state.try_lock(id, "该实例")?;
    let instance = get_instance(&cfg, id)?;
    if instance.status == "running" { return Err("请先停止该实例，再删除。".into()); }
    let store = store_dir(&cfg, id);
    progress.working("正在移入回收站…", format!("正在移动「{}」的实例文件夹，文件较多时请稍候…", instance.name));
    crate::recycle::move_to_recycle_bin(&store, progress)?;
    progress.phase(100.0, "已移入回收站", format!("「{}」已离开实例列表，可在 Windows 回收站中还原。", instance.name));
    Ok(ActionResult { message: format!("已将实例「{}」移入 Windows 回收站，可在回收站中还原。", instance.name), instance: None, backup: None })
}

pub fn duplicate_instance(state: &AppState, id: &str, progress: &ProgressReporter) -> Result<Instance, String> {
    let cfg = state.config();
    let _guard = state.try_lock(id, "该实例")?;
    let source = get_instance(&cfg, id)?;
    if source.status == "running" { return Err("请先停止源实例，再复制；这样能保证配置与会话一致。".into()); }
    let mut name = format!("{} - 副本", source.name);
    let mut n = 2;
    while list_instances(&cfg).iter().any(|i| i.name.eq_ignore_ascii_case(&name)) {
        name = format!("{} - 副本 {}", source.name, n);
        n += 1;
    }
    validate_instance_name(&name)?;
    let new_id_value = new_id();
    let target = store_dir(&cfg, &new_id_value);
    let new_ws = target.join("workspace");
    let copy_title = "正在复制实例…";
    progress.working(copy_title, format!("正在复制「{}」的官方配置与会话…", source.name));
    let result = (|| -> Result<Instance, String> {
        let canonical_src = fs::canonicalize(store_dir(&cfg, &source.id)).map_err(|e| format!("找不到源实例目录：{e}"))?;
        let filter_base = canonical_src.clone();
        let filter = move |p: &Path| {
            let Ok(rel) = p.strip_prefix(&filter_base) else { return false; };
            let first = rel.components().next().and_then(|c| c.as_os_str().to_str()).unwrap_or("").to_lowercase();
            ["config", "electron", "instance.json"].contains(&first.as_str())
        };
        let mut copied = 0u64;
        let mut on_file = |path: &Path| {
            copied = copied.saturating_add(1);
            let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("文件");
            progress.tick(copy_title, &format!("已复制 {copied} 个文件 · 正在处理 {name}"));
        };
        copy_tree_observed(&canonical_src, &target, &filter, &mut on_file)?;
        for d in ["logs", "config", "electron", "workspace"] {
            fs::create_dir_all(target.join(d)).map_err(|e| format!("创建副本目录失败：{e}"))?;
        }
        prepare_workspace(&new_ws)?;
        crate::official::sanitize_copied_profile(&target.join("config"));
        for lock in ["SingletonLock", "SingletonCookie", "SingletonSocket", "lockfile"] {
            let p = target.join("electron").join(lock);
            if p.is_file() || p.is_symlink() { let _ = fs::remove_file(p); }
        }
        let mut inst = source.clone();
        inst.id = new_id_value.clone();
        inst.name = name.clone();
        inst.folder = format!("instances\\{new_id_value}");
        inst.workspace = normalize_path(&new_ws);
        inst.created_at = now_iso();
        inst.last_started_at = None;
        inst.last_stopped_at = None;
        inst.last_error = None;
        inst.pid = None;
        inst.history = vec![HistoryEntry { action: "从实例复制".into(), version: source.version.clone(), at: now_iso(), note: format!("源实例：{}；官方配置与会话已复制，工作区为空白目录", source.name) }];
        inst.status.clear(); inst.store_path.clear(); inst.config_path.clear(); inst.plugins_path.clear(); inst.data_path.clear(); inst.logs_path.clear();
        save_raw(&cfg, &inst)?;
        refresh(&mut inst, &cfg);
        Ok(inst)
    })();
    if result.is_err() { let _ = remove_dir_checked(&instances_dir(&cfg), &target); }
    let instance = result?;
    progress.phase(100.0, "副本已创建", format!("已创建「{}」。", instance.name));
    Ok(instance)
}

pub fn migrate_storage(state: &AppState, new_root: String, progress: &ProgressReporter) -> Result<String, String> {
    let _guard = state.try_lock("global", "存储迁移")?;
    let title = "正在迁移存储…";
    progress.working(title, "正在检查并准备新的存储位置…");
    let mut cfg = state.config();
    let new_path = PathBuf::from(normalize_path(Path::new(&new_root)));
    if !new_path.is_absolute() { return Err("存储位置必须是绝对路径。".into()); }
    let old_root = data_root(&cfg);
    if same_path(&old_root, &new_path) { return Ok("存储位置没有变化。".into()); }
    if list_instances(&cfg).iter().any(|i| i.status == "running" || i.status == "starting") { return Err("有实例正在运行，请先全部停止再迁移数据。".into()); }
    let old_canon = fs::canonicalize(&old_root).unwrap_or_else(|_| old_root.clone());
    let new_canon = fs::canonicalize(&new_path).unwrap_or_else(|_| new_path.clone());
    if new_canon.starts_with(&old_canon) || old_canon.starts_with(&new_canon) { return Err("新位置不能位于旧数据目录内部，也不能包含旧数据目录。".into()); }
    fs::create_dir_all(&new_path).map_err(|e| format!("无法创建新存储目录：{e}"))?;
    let probe = new_path.join(".write-test"); fs::write(&probe, b"ok").map_err(|e| format!("新存储位置不可写：{e}"))?; let _ = fs::remove_file(&probe);
    for name in ["instances", "versions", "backups", "downloads", "shared", "logs", "trash"] {
        let from = old_root.join(name); let to = new_path.join(name);
        if from.exists() {
            if to.exists() { return Err(format!("新存储位置已包含 {name}，为避免合并冲突请选择空目录或新的子目录。")); }
            progress.working(title, format!("正在迁移 {name} 数据，请稍候…"));
            if fs::rename(&from, &to).is_err() {
                let mut moved = 0u64;
                let mut observed = |path: &Path| {
                    moved += 1;
                    let file_name = path.file_name().and_then(|n| n.to_str()).unwrap_or("文件");
                    progress.tick(title, &format!("正在迁移 {name}：已复制 {moved} 个文件 · {file_name}"));
                };
                copy_tree_observed(&from, &to, &|_| true, &mut observed).map_err(|e| format!("迁移 {name} 失败：{e}"))?;
            }
        }
    }
    progress.phase(96.0, title, "正在保存新的存储位置配置…");
    cfg.data_root = new_path.to_string_lossy().to_string();
    for entry in fs::read_dir(new_path.join("instances")).into_iter().flatten().flatten() {
        let config = entry.path().join("config");
        if config.is_dir() { crate::official::sanitize_copied_profile(&config); }
    }
    state.update_config(cfg.clone())?;
    let _ = fs::create_dir_all(&old_root);
    let _ = tail_log(&old_root, "storage", &format!("数据已迁移到 {}", cfg.data_root));
    progress.phase(100.0, "存储迁移完成", format!("数据已迁移到 {}", cfg.data_root));
    Ok(format!("数据已迁移到 {}", cfg.data_root))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn optional_instance_name_is_accepted() {
        assert_eq!(validate_instance_name_optional("").unwrap(), None);
        assert_eq!(validate_instance_name_optional("   ").unwrap(), None);
        assert_eq!(validate_instance_name_optional("写作助手").unwrap().as_deref(), Some("写作助手"));
    }

    #[test]
    fn detect_version_from_receipt_or_folder() {
        let base = std::env::temp_dir().join(format!("qm-detect-{}", new_id()));
        let root = base.join("0.3.0-rc.4");
        fs::create_dir_all(&root).unwrap();
        let exe = root.join(crate::official::OFFICIAL_EXE_NAME);
        fs::write(&exe, b"exe").unwrap();
        assert_eq!(detect_version(&exe, ""), "0.3.0-rc.4");
        crate::official::write_receipt(&root, &crate::official::OfficialReceipt {
            version: "9.9.9".into(), installed_at: "now".into(), exe: exe.to_string_lossy().to_string(), ..Default::default()
        }).unwrap();
        assert_eq!(detect_version(&exe, ""), "9.9.9");
        let _ = fs::remove_dir_all(&base);
    }
}
