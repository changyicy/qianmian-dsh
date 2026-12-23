use crate::models::{ActionResult, HistoryEntry, Instance};
use crate::progress::ProgressReporter;
use crate::state::{data_root, ensure_layout, AppState};
use crate::util::*;
use serde_json::{json, Value};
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
    pub version: String,
    #[serde(default)]
    pub runtime_exe: String,
    #[serde(default)]
    pub source: String,
}

fn instances_dir(cfg: &crate::models::Config) -> PathBuf {
    data_root(cfg).join("versions")
}

fn store_dir(cfg: &crate::models::Config, id: &str) -> PathBuf {
    instances_dir(cfg).join(id)
}

fn meta_path(store: &Path) -> PathBuf {
    store.join("instance.json")
}

pub fn refresh(instance: &mut Instance, cfg: &crate::models::Config) {
    let store = store_dir(cfg, &instance.id);
    instance.store_path = store.to_string_lossy().to_string();
    instance.config_path = store.join("config").to_string_lossy().to_string();
    instance.data_path = store.join("electron").to_string_lossy().to_string();
    instance.logs_path = store.join("logs").to_string_lossy().to_string();
    instance.plugins_path = store.join("plugins").to_string_lossy().to_string();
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
    let path = meta_path(&store_dir(cfg, id));
    let text = fs::read_to_string(&path).map_err(|_| "找不到该实例，可能已被删除。".to_string())?;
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
    let bytes = serde_json::to_vec_pretty(&to_save).map_err(|e| e.to_string())?;
    atomic_write(&meta_path(&store_dir(cfg, &instance.id)), &bytes)
}

pub fn list_instances(cfg: &crate::models::Config) -> Vec<Instance> {
    let mut list = Vec::new();
    if let Ok(entries) = fs::read_dir(instances_dir(cfg)) {
        for entry in entries.flatten() {
            let path = entry.path().join("instance.json");
            if let Ok(text) = fs::read_to_string(path) {
                if let Ok(mut item) = serde_json::from_str::<Instance>(&text) {
                    let was_running = item.pid.map(process_alive).unwrap_or(false);
                    refresh(&mut item, cfg);
                    if was_running && item.status == "running" {
                        item.status = "running".into();
                    }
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

fn prepare_workspace(path: &Path) -> Result<bool, String> {
    validate_instance_name(path.file_name().and_then(|s| s.to_str()).unwrap_or("workspace"))?;
    let existed = path.exists();
    fs::create_dir_all(path).map_err(|e| format!("无法创建工作区目录：{e}"))?;
    let probe = path.join(".qianmian-write-test");
    fs::write(&probe, b"ok").map_err(|e| format!("工作区不可写：{e}"))?;
    let _ = fs::remove_file(probe);
    Ok(existed)
}

pub fn ensure_workspace_registry(config_dir: &Path, workspace: &Path) -> Result<(), String> {
    let path = config_dir.join("storages").join("workspace.json");
    let workspace_norm = normalize_path(workspace);
    let ws_id = format!("ws-{}", new_id());
    let now = now_utc_millis();
    let mut root = if path.exists() {
        serde_json::from_str::<Value>(&fs::read_to_string(&path).map_err(|e| e.to_string())?).map_err(|e| format!("工作区登记文件损坏：{e}"))?
    } else {
        json!({ "unit": { "name": "workspace", "version": 2 }, "global": {}, "tables": { "workspaces": {} } })
    };
    let existing = root.pointer("/tables/workspaces").and_then(Value::as_object).cloned().unwrap_or_default();
    if existing.values().any(|v| v.get("path").and_then(Value::as_str).map(|p| p.to_lowercase()) == Some(workspace_norm.to_lowercase())) {
        return Ok(());
    }
    let entry = json!({ "path": workspace_norm, "title": "default-workspace", "sessionIds": [], "createdAt": now, "updatedAt": now });
    root["tables"]["workspaces"][&ws_id] = entry;
    if root.pointer("/global/initialized").and_then(Value::as_bool).unwrap_or(false) {
        if let Some(ids) = root.pointer_mut("/global/workspaceIds").and_then(Value::as_array_mut) {
            ids.push(Value::String(ws_id.clone()));
        }
    } else {
        root["global"] = json!({ "initialized": true, "workspaceIds": [ws_id], "archivedSessionIds": [], "pinnedSessionIds": [], "defaultWorkspaceId": ws_id });
    }
    let bytes = serde_json::to_vec_pretty(&root).map_err(|e| e.to_string())?;
    atomic_write(&path, &bytes)
}

pub fn rewrite_workspace_registry(config_dir: &Path, old_workspace: &Path, new_workspace: &Path) -> Result<usize, String> {
    let path = config_dir.join("storages").join("workspace.json");
    if !path.exists() {
        return Ok(0);
    }
    let mut root: Value = serde_json::from_str(&fs::read_to_string(&path).map_err(|e| e.to_string())?).map_err(|e| format!("工作区登记文件损坏：{e}"))?;
    let old = normalize_path(old_workspace);
    let new = normalize_path(new_workspace);
    let mut changed = 0;
    if let Some(workspaces) = root.pointer_mut("/tables/workspaces").and_then(Value::as_object_mut) {
        for ws in workspaces.values_mut() {
            let current = ws.get("path").and_then(Value::as_str).unwrap_or("").to_string();
            if current.to_lowercase() == old.to_lowercase() {
                ws["path"] = Value::String(new.clone());
                ws["updatedAt"] = Value::String(now_utc_millis());
                changed += 1;
            } else if Path::new(&current).starts_with(&old) {
                let suffix = Path::new(&current).strip_prefix(&old).unwrap_or(Path::new(""));
                ws["path"] = Value::String(normalize_path(&Path::new(&new).join(suffix)));
                ws["updatedAt"] = Value::String(now_utc_millis());
                changed += 1;
            }
        }
    }
    if changed > 0 {
        atomic_write(&path, &serde_json::to_vec_pretty(&root).map_err(|e| e.to_string())?)?;
    }
    Ok(changed)
}

/// Keep the real, instance-private plugin directory at versions\<id>\plugins\node_modules.
/// DSH resolves profile plugins below DSH_HOME; a directory junction makes both paths name the same isolated folder.
/// The real path must contain a parent literally named `node_modules`: Node ESM resolves package
/// specifiers from the realpath of the importing file, so a junction directly to `plugins` breaks
/// peer/hoisted dependency resolution (`ERR_MODULE_NOT_FOUND`) for official DSH plugins.
pub(crate) fn ensure_plugin_link(store: &Path) -> Result<(), String> {
    let plugins = store.join("plugins");
    fs::create_dir_all(&plugins).map_err(|e| format!("无法创建插件目录：{e}"))?;
    let modules = plugins.join("node_modules");
    fs::create_dir_all(&modules).map_err(|e| format!("无法创建插件包目录：{e}"))?;
    // Upgrade instances created before the node_modules layout: their installed packages
    // and pnpm metadata sit directly under `plugins`.
    for entry in fs::read_dir(&plugins).map_err(|e| format!("读取插件目录失败：{e}"))? {
        let entry = entry.map_err(|e| format!("读取插件目录项失败：{e}"))?;
        if entry.file_name() == "node_modules" {
            continue;
        }
        let target = modules.join(entry.file_name());
        if target.exists() || fs::symlink_metadata(&target).is_ok() {
            continue;
        }
        fs::rename(entry.path(), &target).map_err(|e| format!("迁移旧插件目录失败：{e}"))?;
    }
    let parent = store.join("config").join("profiles").join("desktop");
    fs::create_dir_all(&parent).map_err(|e| format!("无法创建配置目录：{e}"))?;
    let link = parent.join("node_modules");
    let mut linked = false;
    if let Ok(meta) = fs::symlink_metadata(&link) {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
        if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0 {
            return Err("实例插件映射位置已被普通文件夹占用，请检查该实例配置目录。".into());
        }
        let expected = fs::canonicalize(&modules).ok();
        linked = expected.is_some() && fs::canonicalize(&link).ok() == expected;
        if !linked {
            let status = Command::new("cmd.exe")
                .args(["/D", "/C", "rmdir"])
                .arg(&link)
                .creation_flags(0x08000000)
                .status()
                .map_err(|e| format!("无法移除旧插件目录映射：{e}"))?;
            if !status.success() {
                return Err("无法移除旧插件目录映射，请检查磁盘权限。".into());
            }
        }
    }
    if !linked {
        let status = Command::new("cmd.exe")
            .args(["/D", "/C", "mklink", "/J"])
            .arg(&link)
            .arg(&modules)
            .creation_flags(0x08000000)
            .status()
            .map_err(|e| format!("无法建立插件目录映射：{e}"))?;
        if !status.success() || !link.is_dir() {
            return Err("无法建立实例插件目录映射，请检查磁盘权限。".into());
        }
    }
    // Official shared libraries are optional peer dependencies of profile plugins. Seed them
    // into the instance's own plugin directory so plugins enable offline on a clean profile.
    crate::asar_peers::seed_shared_peers(store)?;
    Ok(())
}

/// Copy a complete installed runtime into an instance's own directory. No executable, library or resource is shared with another instance.
fn copy_runtime_install(source_dir: &Path, store: &Path, progress: &ProgressReporter) -> Result<(), String> {
    if source_dir.join("instance.json").is_file() {
        return Err("不能把另一个实例的目录直接当作安装源；请选择未改造的 DSH 安装目录。".into());
    }
    let source = fs::canonicalize(source_dir).map_err(|e| format!("找不到安装目录：{e}"))?;
    let src = source.clone();
    let filter = move |p: &Path| {
        let Ok(rel) = p.strip_prefix(&src) else { return false; };
        let mut parts = rel.components();
        let top = parts.next().and_then(|c| c.as_os_str().to_str()).unwrap_or("").to_lowercase();
        // Runtime state from a previous run never belongs in a fresh instance.
        if ["instance.json", "config", "electron", "logs", "plugins", "workspace", "trash"].contains(&top.as_str()) && parts.next().is_none() {
            return false;
        }
        let name = p.file_name().and_then(|n| n.to_str()).unwrap_or("").to_lowercase();
        // Leftovers from Electron's update cleanup are not part of the runtime.
        !name.starts_with("app.asar.purge-")
    };
    let title = "正在复制 DSH 运行时…";
    let mut copied = 0u64;
    let mut on_file = |path: &Path| {
        copied = copied.saturating_add(1);
        let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("文件");
        progress.tick(title, &format!("已复制 {copied} 个文件 · 正在处理 {name}"));
    };
    copy_tree_observed(&source, store, &filter, &mut on_file)
}

pub fn create_instance(app: &AppHandle, state: &AppState, _input: CreateInput, progress: &ProgressReporter) -> Result<Instance, String> {
    let input = _input;
    let cfg = state.config();
    ensure_layout(&cfg)?;
    let preparing = if input.source.trim() == "download" {
        "正在校验并准备已下载的 DSH，请稍候…"
    } else {
        "正在检查本机 DSH 安装目录，请稍候…"
    };
    progress.working("正在安装实例…", preparing);
    let id = new_id();
    // A name is optional for a new instance. The generated fallback is a real, unique name, never the old example label.
    let name = if input.name.trim().is_empty() { format!("实例 {}", &id[..8]) } else { validate_instance_name(&input.name)? };
    ensure_unique_name(&cfg, &name, None)?;
    let from_downloads = input.source.trim() == "download";
    let runtime = if from_downloads {
        crate::download::prepare_downloaded_runtime(state, input.version.trim())?
    } else {
        if input.runtime_exe.trim().is_empty() { return Err("请选择本机 DSH 程序，或改用「官网最新版」。".into()); }
        let p = PathBuf::from(input.runtime_exe.trim());
        if !p.is_file() { return Err(format!("找不到运行时程序：{}", p.display())); }
        p
    };
    // A selected Qianmian instance is more than its executable: its private plugin profile
    // travels with it. Plain DSH installs (including copies of an executable) stay generic.
    let plugin_source = if from_downloads { None } else { crate::plugin_migration::detect_qianmian_plugin_source(&runtime) };
    let source_dir = fs::canonicalize(runtime.parent().ok_or("运行时路径无效。")?).map_err(|e| format!("找不到安装目录：{e}"))?;
    let relative_exe = runtime.file_name().ok_or("运行时路径无效。")?;
    let store = store_dir(&cfg, &id);
    // Each instance is self-contained below the launcher root's versions directory.
    progress.working("正在复制 DSH 程序与资源…", "正在写入实例自己的文件夹，完成后会自动继续。");
    copy_runtime_install(&source_dir, &store, progress)?;
    progress.phase(90.0, "正在初始化实例…", "正在建立独立的工作区、插件目录与实例记录…");
    let mut inherited_plugins = None;
    let result = (|| -> Result<Instance, String> {
        let runtime = store.join(relative_exe);
        if !runtime.is_file() { return Err("复制运行时后未找到实例自己的程序文件。".into()); }
        let workspace = store.join("workspace");
        for d in ["config", "electron", "logs", "plugins", "workspace"] {
            fs::create_dir_all(store.join(d)).map_err(|e| format!("创建实例目录失败：{e}"))?;
        }
        ensure_plugin_link(&store)?;
        if let Some(source) = &plugin_source {
            let migrated = crate::plugin_migration::migrate_plugin_environment(source, &store, progress)?;
            inherited_plugins = Some(migrated);
        }
        prepare_workspace(&workspace)?;
        ensure_workspace_registry(&store.join("config"), &workspace)?;
        let mut instance = Instance {
            id: id.clone(), name, folder: format!("versions\\{id}"), version: input.version.trim().to_string(), source: if from_downloads { "download".into() } else { "local".into() }, runtime_exe: runtime.to_string_lossy().to_string(), workspace: workspace.to_string_lossy().to_string(), created_at: now_iso(), ..Default::default()
        };
        let note = if from_downloads {
            "从千面下载文件夹的已校验离线包完整安装，程序、插件、配置与工作区相互独立".to_string()
        } else if let Some(migrated) = &inherited_plugins {
            format!("从本机千面实例继承程序、{} 个插件依赖、插件设置与账号环境；会话和工作区保持独立", migrated.packages)
        } else {
            "从本机完整安装目录复制，插件、配置与工作区相互独立".into()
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
    if let Some(migrated) = &inherited_plugins {
        progress.phase(100.0, "实例已创建", format!("程序、{} 个插件依赖及私有配置已写入独立文件夹。", migrated.packages));
    } else {
        progress.phase(100.0, "实例已创建", "程序、配置与工作区已写入独立文件夹。");
    }
    Ok(instance)
}

fn find_runtime(root: &Path, version: &str) -> Result<PathBuf, String> {
    let versions = root.join("versions");
    let mut candidates = Vec::new();
    if let Ok(dirs) = fs::read_dir(&versions) {
        for d in dirs.flatten() {
            if !version.is_empty() && !d.file_name().to_string_lossy().contains(version) { continue; }
            for relative in ["deepseek-harness.exe", "DeepSeek Harness.exe", "resources/app/dsh/Resources/deepseek-harness.exe"] {
                let p = d.path().join(relative);
                if p.is_file() { candidates.push(p); }
            }
            if let Ok(entries) = fs::read_dir(d.path()) {
                for e in entries.flatten() {
                    if e.path().extension().and_then(|s| s.to_str()).map(|s| s.eq_ignore_ascii_case("exe")).unwrap_or(false) && e.file_name().to_string_lossy().to_lowercase().contains("deepseek") {
                        candidates.push(e.path());
                    }
                }
            }
        }
    }
    candidates.into_iter().next().ok_or_else(|| "尚未安装该版本的 DSH 运行时。请在创建实例时从官网获取最新版，或改为选择本机程序。".into())
}

pub fn update_instance(state: &AppState, id: &str, name: String, workspace: String) -> Result<Instance, String> {
    let cfg = state.config();
    let _guard = state.try_lock(id, "该实例")?;
    let mut instance = load_raw(&cfg, id)?;
    refresh(&mut instance, &cfg);
    if instance.status == "running" { return Err("请先停止该实例，再修改名称或默认工作区。".into()); }
    let new_name = validate_instance_name(&name)?;
    ensure_unique_name(&cfg, &new_name, Some(id))?;
    // The default workspace is part of the instance sandbox and never points at another instance or a shared Documents folder.
    let new_ws = store_dir(&cfg, id).join("workspace");
    if !workspace.trim().is_empty() && !same_path(Path::new(&workspace), &new_ws) {
        return Err("工作区固定在实例目录的 workspace 中；这里只能修改实例名称。".into());
    }
    let old_ws = PathBuf::from(&instance.workspace);
    if !same_path(&old_ws, &new_ws) {
        let existed = new_ws.exists();
        prepare_workspace(&new_ws)?;
        let cfg_dir = store_dir(&cfg, id).join("config");
        match rewrite_workspace_registry(&cfg_dir, &old_ws, &new_ws) {
            Ok(_) => { instance.workspace = new_ws.to_string_lossy().to_string(); }
            Err(e) => { if !existed { let _ = fs::remove_dir_all(&new_ws); } return Err(e); }
        }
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
    for arg in &cfg.launch_args {
        cmd.arg(arg);
    }
    cmd.current_dir(workspace);
    for key in ["DSH_HOME", "DSH_PROFILE", "DSH_PROFILE_DIR", "DSH_SESSION_ID", "DSH_SHELL", "DSH_WEB_URL", "DSH_INSTALL_DIR", "DSH_NODE_EXECUTABLE", "DSH_DESKTOP_PNPM_ENTRY", "DSH_DESKTOP_DSH_DIR", "DSH_DESKTOP_PRIMARY_RUNTIME_DIR", "DSH_PRIMARY_RUNTIME", "DSH_SWITCHER_HOME", "QIANMIAN_DSH_HOME", "MNEMON_DATA_DIR", "ELECTRON_RUN_AS_NODE", "NODE_OPTIONS", "NODE_PATH"] {
        cmd.env_remove(key);
    }
    cmd.env("DSH_HOME", config_dir);
    // Restored snapshots may carry their old mnemon database privately below DSH_HOME.
    // Redirect only such instances; ordinary instances keep mnemon's normal data path.
    let private_mnemon = config_dir.join("mnemon-data");
    if private_mnemon.is_dir() {
        cmd.env("MNEMON_DATA_DIR", &private_mnemon);
    }
    cmd.env("QIANMIAN_INSTANCE_ID", config_dir.parent().and_then(|p| p.file_name()).and_then(|n| n.to_str()).unwrap_or(""));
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
    if !runtime.is_file() { return Err(format!("运行时不存在：{}。请重新安装或修复该实例。", runtime.display())); }
    let workspace = PathBuf::from(&instance.workspace);
    if !workspace.is_dir() { return Err(format!("工作区目录不存在：{}。请先重新创建该目录。", workspace.display())); }
    let store = store_dir(&cfg, id);
    let _ = fs::create_dir_all(store.join("logs"));
    ensure_plugin_link(&store)?;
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
    // Monitor without blocking the command. A GUI app may fork and the launcher process exit quickly;
    // in that case we still report that the launcher exited and leave diagnosis logs.
    let app_cfg = cfg.clone();
    let state_clone = state.clone();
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
                    let _ = state_clone;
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
        // Some Electron apps ignore WM_CLOSE while hidden to tray. Only the confirmed instance PID tree is ended.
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
    crate::recycle::move_to_recycle_bin(&store)?;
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
    progress.working(copy_title, format!("正在复制「{}」的程序、配置与插件…", source.name));
    let result = (|| -> Result<Instance, String> {
        let src_store = store_dir(&cfg, &source.id);
        let canonical_src = fs::canonicalize(&src_store).map_err(|e| format!("找不到源实例目录：{e}"))?;
        let filter_src = canonical_src.clone();
        // A copy is a new complete installation: binaries/resources are copied, not linked to the source.
        let filter = move |p: &Path| {
            let Ok(rel) = p.strip_prefix(&filter_src) else { return false; };
            let first = rel.components().next().and_then(|c| c.as_os_str().to_str()).unwrap_or("").to_lowercase();
            if ["logs", "workspace", "instance.json"].contains(&first.as_str()) { return false; }
            let rel_norm = rel.to_string_lossy().replace('/', "\\").to_lowercase();
            if rel_norm == "config\\profiles\\desktop\\node_modules" || rel_norm.starts_with("config\\profiles\\desktop\\node_modules\\") { return false; }
            true
        };
        let mut copied = 0u64;
        let mut on_file = |path: &Path| {
            copied = copied.saturating_add(1);
            let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("文件");
            progress.tick(copy_title, &format!("已复制 {copied} 个文件 · 正在处理 {name}"));
        };
        copy_tree_observed(&canonical_src, &target, &filter, &mut on_file)?;
        progress.phase(88.0, "正在整理副本…", "程序与资源已复制，正在调整副本的工作区记录与目录映射…");
        for d in ["logs", "config", "electron", "plugins", "workspace"] {
            fs::create_dir_all(target.join(d)).map_err(|e| format!("创建副本目录失败：{e}"))?;
        }
        ensure_plugin_link(&target)?;
        prepare_workspace(&new_ws)?;
        let mut new_ws_json = false;
        let ws_file = target.join("config").join("storages").join("workspace.json");
        if ws_file.exists() {
            // Keep conversation/workspace ids from the copied profile, but every path must resolve inside the copy.
            if let Ok(text) = fs::read_to_string(&ws_file) {
                if let Ok(mut v) = serde_json::from_str::<Value>(&text) {
                    if let Some(workspaces) = v.pointer_mut("/tables/workspaces").and_then(Value::as_object_mut) {
                        for ws in workspaces.values_mut() {
                            ws["path"] = Value::String(normalize_path(&new_ws));
                            ws["updatedAt"] = json!(now_utc_millis());
                        }
                        atomic_write(&ws_file, &serde_json::to_vec_pretty(&v).map_err(|e| e.to_string())?)?;
                        new_ws_json = true;
                    }
                }
            }
        }
        if !new_ws_json { ensure_workspace_registry(&target.join("config"), &new_ws)?; }
        // Electron session locks/cache are per-process and must never be copied.
        for lock in ["SingletonLock", "SingletonCookie", "SingletonSocket", "lockfile"] {
            let p = target.join("electron").join(lock); if p.is_file() || p.is_symlink() { let _ = fs::remove_file(p); }
        }
        let runtime_rel = Path::new(&source.runtime_exe).strip_prefix(&src_store).ok().map(|p| p.to_path_buf()).unwrap_or_else(|| PathBuf::from(Path::new(&source.runtime_exe).file_name().unwrap_or_default()));
        let copied_runtime = target.join(runtime_rel);
        if !copied_runtime.is_file() { return Err("复制后未找到副本自己的 DSH 程序文件。".into()); }
        let mut inst = source.clone();
        inst.id = new_id_value.clone(); inst.name = name.clone(); inst.folder = format!("versions\\{new_id_value}"); inst.runtime_exe = copied_runtime.to_string_lossy().to_string(); inst.workspace = new_ws.to_string_lossy().to_string(); inst.created_at = now_iso(); inst.last_started_at = None; inst.last_stopped_at = None; inst.last_error = None; inst.pid = None; inst.history = vec![HistoryEntry { action: "从实例复制".into(), version: source.version.clone(), at: now_iso(), note: format!("源实例：{}；完整安装、配置、会话与插件已复制，工作区为空白目录", source.name) }]; inst.status.clear(); inst.store_path.clear(); inst.config_path.clear(); inst.plugins_path.clear(); inst.data_path.clear(); inst.logs_path.clear();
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
                let mut on_file = |path: &Path| {
                    moved = moved.saturating_add(1);
                    let file_name = path.file_name().and_then(|n| n.to_str()).unwrap_or("文件");
                    progress.tick(title, &format!("正在迁移 {name}：已复制 {moved} 个文件 · {file_name}"));
                };
                copy_tree_observed(&from, &to, &|_| true, &mut on_file).map_err(|e| format!("迁移 {name} 失败：{e}"))?;
            }
        }
    }
    progress.phase(96.0, title, "正在保存新的存储位置配置…");
    cfg.data_root = new_path.to_string_lossy().to_string();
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
    fn plugin_link_uses_real_node_modules_and_upgrades_legacy_layout() {
        let root = std::env::temp_dir().join(format!("qianmian-plugin-link-{}", new_id()));
        let store = root.join("versions").join("instance");
        fs::create_dir_all(store.join("plugins").join("legacy-plugin")).unwrap();
        fs::write(store.join("plugins").join("legacy-plugin").join("index.js"), b"export {};").unwrap();
        let link = store.join("config").join("profiles").join("desktop").join("node_modules");

        ensure_plugin_link(&store).unwrap();
        let modules = store.join("plugins").join("node_modules");
        assert!(modules.is_dir());
        assert_eq!(fs::read(modules.join("legacy-plugin").join("index.js")).unwrap(), b"export {};");
        assert_eq!(fs::canonicalize(&link).unwrap(), fs::canonicalize(&modules).unwrap());
        // Idempotent on repeated calls.
        ensure_plugin_link(&store).unwrap();
        assert_eq!(fs::canonicalize(&link).unwrap(), fs::canonicalize(&modules).unwrap());
        // A legacy junction pointing directly at `plugins` is repaired to `plugins\node_modules`.
        Command::new("cmd.exe")
            .args(["/D", "/C", "rmdir"])
            .arg(&link)
            .creation_flags(0x08000000)
            .status()
            .unwrap();
        Command::new("cmd.exe")
            .args(["/D", "/C", "mklink", "/J"])
            .arg(&link)
            .arg(store.join("plugins"))
            .creation_flags(0x08000000)
            .status()
            .unwrap();
        ensure_plugin_link(&store).unwrap();
        assert_eq!(fs::canonicalize(&link).unwrap(), fs::canonicalize(&modules).unwrap());
        let _ = fs::remove_dir_all(&root);
    }
}
