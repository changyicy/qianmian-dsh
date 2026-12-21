use crate::instance::{ensure_workspace_registry, get_instance, load_raw, rewrite_workspace_registry};
use crate::models::{ActionResult, BackupMeta, Instance};
use crate::state::{data_root, ensure_layout, AppState};
use crate::util::*;
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use walkdir::WalkDir;
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipArchive, ZipWriter};

const FORMAT: &str = "qianmian-dsh-backup-v1";

fn backups_dir(state: &AppState) -> PathBuf { data_root(&state.config()).join("backups") }

fn valid_kind(kind: &str) -> bool { matches!(kind, "full" | "config" | "plugins" | "workspace") }

fn find_runtime_exe(install_dir: &Path) -> Option<PathBuf> {
    ["deepseek-harness.exe", "DeepSeek Harness.exe", "resources/app/dsh/Resources/deepseek-harness.exe"].iter()
        .map(|rel| rel.split('/').fold(install_dir.to_path_buf(), |p, part| p.join(part)))
        .find(|p| p.is_file())
}

// Self-contained legacy packages use relocatable tokens in their profile patch.
// Resolve them only inside the freshly restored instance, never to the package staging path or the user's original CLI.
fn rewrite_embedded_mnemon_paths(config_dir: &Path) -> Result<(), String> {
    let patch = config_dir.join("profiles").join("desktop").join("cordis.patch.yml");
    if !patch.is_file() { return Ok(()); }
    let text = fs::read_to_string(&patch).map_err(|e| format!("读取恢复后的配置补丁失败：{e}"))?;
    if !text.contains("__QIANMIAN_MNEMON_CLI__") && !text.contains("__QIANMIAN_MNEMON_DIR__") { return Ok(()); }
    let private = config_dir.join("mnemon-data");
    let cli = private.join("bin").join("mnemon.exe");
    if !private.is_dir() || !cli.is_file() { return Err("恢复包声明使用私有记忆组件，但缺少 mnemon-data 或内嵌 CLI。".into()); }
    let rewritten = text
        .replace("__QIANMIAN_MNEMON_CLI__", &cli.to_string_lossy())
        .replace("__QIANMIAN_MNEMON_DIR__", &private.to_string_lossy());
    atomic_write(&patch, rewritten.as_bytes())?;
    Ok(())
}

fn should_skip(path: &Path, root: &Path) -> bool {
    let rel = path.strip_prefix(root).unwrap_or(path);
    let text = rel.to_string_lossy().replace('/', "\\").to_lowercase();
    // Runtime caches and singleton locks are transient; credentials, cookie jars, profiles and sessions stay in config/electron backups.
    text.contains("\\cache\\") || text.contains("\\code cache\\") || text.contains("\\gpucache\\") || text.ends_with("\\cache") || text.ends_with("\\gpucache") || text.contains("singleton") || text.ends_with("\\lockfile") || text.ends_with(".log")
}

fn add_dir(zip: &mut ZipWriter<File>, prefix: &str, root: &Path, filter: &dyn Fn(&Path) -> bool) -> Result<u64, String> {
    if !root.exists() { return Ok(0); }
    let mut bytes = 0u64;
    let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated).unix_permissions(0o644);
    for entry in WalkDir::new(root).follow_links(false).into_iter().filter_map(Result::ok) {
        let path = entry.path();
        if path == root { continue; }
        if should_skip(path, root) || !filter(path) { continue; }
        if entry.file_type().is_symlink() { continue; }
        let rel = path.strip_prefix(root).unwrap_or(path).to_string_lossy().replace('\\', "/");
        let name = format!("{prefix}/{rel}");
        if entry.file_type().is_dir() { zip.add_directory(format!("{name}/"), opts).map_err(|e| e.to_string())?; }
        else if entry.file_type().is_file() {
            let meta = fs::metadata(path).map_err(|e| e.to_string())?;
            bytes += meta.len();
            // Individual files that disappear from a live app are skipped rather than failing the whole backup.
            let Ok(mut file) = File::open(path) else { continue; };
            zip.start_file(name, opts).map_err(|e| e.to_string())?;
            std::io::copy(&mut file, zip).map_err(|e| format!("写入备份失败：{e}"))?;
        }
    }
    Ok(bytes)
}

fn add_group(zip: &mut ZipWriter<File>, prefix: &str, root: &Path, filter: &dyn Fn(&Path) -> bool, file_count: &mut u64, source_bytes: &mut u64) -> Result<(), String> {
    if root.exists() {
        *file_count += WalkDir::new(root).into_iter().filter_map(Result::ok).filter(|e| e.file_type().is_file() && !should_skip(e.path(), root)).count() as u64;
        *source_bytes += add_dir(zip, prefix, root, filter)?;
    }
    Ok(())
}

pub fn create_backup(state: &AppState, id: &str, kind: &str, note: &str) -> Result<BackupMeta, String> {
    if !valid_kind(kind) { return Err("备份类型无效。".into()); }
    let cfg = state.config();
    ensure_layout(&cfg)?;
    let instance = get_instance(&cfg, id)?;
    if kind == "full" && instance.status == "running" { return Err("完整备份包含可能正在写入的会话与配置。请先停止该实例再备份。".into()); }
    let backup_id = format!("bak-{}-{}", compact_time(), &new_id()[..6]);
    let dir = backups_dir(state);
    fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let zip_path = dir.join(format!("{backup_id}.zip"));
    let tmp_zip = dir.join(format!("{backup_id}.partial"));
    let store = PathBuf::from(&instance.store_path);
    let workspace = PathBuf::from(&instance.workspace);
    let result = (|| -> Result<(u64, u64), String> {
        let file = File::create(&tmp_zip).map_err(|e| format!("无法创建备份文件：{e}"))?;
        let mut zip = ZipWriter::new(file);
        let mut source_bytes = 0u64;
        let mut file_count = 0u64;
        let all = |_: &Path| true;
        if kind == "full" || kind == "config" { add_group(&mut zip, "store/config", &store.join("config"), &all, &mut file_count, &mut source_bytes)?; }
        if kind == "full" {
            add_group(&mut zip, "store/electron", &store.join("electron"), &all, &mut file_count, &mut source_bytes)?;
            add_group(&mut zip, "store/logs", &store.join("logs"), &all, &mut file_count, &mut source_bytes)?;
            add_group(&mut zip, "store/plugins", &store.join("plugins"), &all, &mut file_count, &mut source_bytes)?;
        }
        if kind == "plugins" {
            let p = store.join("plugins");
            add_group(&mut zip, "store/plugins", &p, &all, &mut file_count, &mut source_bytes)?;
            let manifest = store.join("config").join("profiles").join("desktop").join("package.json");
            if manifest.is_file() {
                let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
                zip.start_file("store/config/profiles/desktop/package.json", opts).map_err(|e| e.to_string())?;
                let mut f = File::open(&manifest).map_err(|e| e.to_string())?;
                std::io::copy(&mut f, &mut zip).map_err(|e| e.to_string())?;
            }
        }
        if kind == "full" || kind == "workspace" { add_group(&mut zip, "workspace", &workspace, &all, &mut file_count, &mut source_bytes)?; }
        let mut meta = BackupMeta {
            id: backup_id.clone(), instance_id: instance.id.clone(), instance_name: instance.name.clone(), instance_folder: instance.folder.clone(), version: instance.version.clone(), kind: kind.into(), created_at: now_iso(), size_bytes: 0, app_version: env!("CARGO_PKG_VERSION").into(), note: if note.trim().is_empty() { match kind { "full" => "完整备份", "config" => "配置备份", "plugins" => "插件备份", _ => "工作区备份" }.into() } else { note.trim().to_string() },
        };
        meta.size_bytes = 0; // filled from final archive below
        let manifest = serde_json::to_vec_pretty(&serde_json::json!({ "format": FORMAT, "meta": meta, "workspacePath": instance.workspace, "sourceInstanceId": instance.id, "fileCount": file_count, "uncompressedBytes": source_bytes })).map_err(|e| e.to_string())?;
        let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
        zip.start_file("manifest.json", opts).map_err(|e| e.to_string())?;
        zip.write_all(&manifest).map_err(|e| e.to_string())?;
        zip.finish().map_err(|e| format!("完成备份失败：{e}"))?;
        fs::rename(&tmp_zip, &zip_path).map_err(|e| e.to_string())?;
        Ok((file_count, 0))
    })();
    if let Err(e) = result { let _ = fs::remove_file(&tmp_zip); return Err(e); }
    // Rewrite archive metadata with final compressed size would require a second pass; store sidecar metadata.
    let mut meta: BackupMeta = serde_json::from_value(serde_json::json!({
        "id": backup_id, "instanceId": instance.id, "instanceName": instance.name, "instanceFolder": instance.folder, "version": instance.version, "kind": kind, "createdAt": now_iso(), "sizeBytes": fs::metadata(&zip_path).map(|m| m.len()).unwrap_or(0), "appVersion": env!("CARGO_PKG_VERSION"), "note": if note.trim().is_empty() { "备份" } else { note.trim() }
    })).map_err(|e| e.to_string())?;
    meta.size_bytes = fs::metadata(&zip_path).map(|m| m.len()).unwrap_or(0);
    let bytes = serde_json::to_vec_pretty(&meta).map_err(|e| e.to_string())?;
    atomic_write(&dir.join(format!("{backup_id}.json")), &bytes)?;
    Ok(meta)
}

pub fn list_backups(state: &AppState) -> Vec<BackupMeta> {
    let mut list = Vec::new();
    if let Ok(entries) = fs::read_dir(backups_dir(state)) {
        for e in entries.flatten() {
            if e.path().extension().and_then(|s| s.to_str()) == Some("json") {
                if let Ok(text) = fs::read_to_string(e.path()) {
                    if let Ok(m) = serde_json::from_str::<BackupMeta>(&text) { if backups_dir(state).join(format!("{}.zip", m.id)).is_file() { list.push(m); } }
                }
            }
        }
    }
    list.sort_by(|a, b| b.created_at.cmp(&a.created_at));
    list
}

fn sanitize_zip_entry(name: &str) -> Result<PathBuf, String> {
    let normalized = name.replace('\\', "/");
    let mut out = PathBuf::new();
    for part in normalized.split('/') {
        if part.is_empty() || part == "." { continue; }
        if part == ".." || part.contains(':') || part.contains('\0') { return Err("备份包含不安全的路径，已拒绝导入。".into()); }
        out.push(part);
    }
    if out.as_os_str().is_empty() { return Err("备份文件条目无效。".into()); }
    Ok(out)
}

struct VerifiedBackup { manifest: serde_json::Value, meta: BackupMeta, staging: PathBuf }

fn extract_backup(state: &AppState, zip_path: &Path) -> Result<VerifiedBackup, String> {
    let file = File::open(zip_path).map_err(|e| format!("无法打开备份：{e}"))?;
    let mut archive = ZipArchive::new(file).map_err(|e| format!("备份包损坏或不是 ZIP：{e}"))?;
    if archive.len() > 250_000 { return Err("备份文件条目过多，已拒绝导入。".into()); }
    let staging = backups_dir(state).join(".restore").join(new_id());
    fs::create_dir_all(&staging).map_err(|e| e.to_string())?;
    let cleanup_on_error = |stage: &Path| { let _ = fs::remove_dir_all(stage); };
    let mut total = 0u64;
    let mut manifest: Option<serde_json::Value> = None;
    for i in 0..archive.len() {
        let mut entry = archive.by_index(i).map_err(|e| e.to_string())?;
        let name = entry.name().replace('\\', "/");
        if name == "manifest.json" {
            if entry.size() > 1024 * 1024 { cleanup_on_error(&staging); return Err("备份清单异常。".into()); }
            let mut s = String::new(); entry.read_to_string(&mut s).map_err(|e| e.to_string())?;
            manifest = Some(serde_json::from_str(&s).map_err(|e| format!("备份清单损坏：{e}"))?);
            continue;
        }
        let rel = sanitize_zip_entry(&name)?;
        let first = rel.components().next().and_then(|c| c.as_os_str().to_str()).unwrap_or("");
        if first != "store" && first != "workspace" { cleanup_on_error(&staging); return Err(format!("备份包含未知条目：{name}")); }
        if entry.is_dir() { fs::create_dir_all(staging.join(&rel)).map_err(|e| e.to_string())?; continue; }
        total = total.saturating_add(entry.size());
        if total > 200 * 1024 * 1024 * 1024 { cleanup_on_error(&staging); return Err("备份解压后超过 200 GB 限制。".into()); }
        let out = staging.join(&rel);
        fs::create_dir_all(out.parent().unwrap()).map_err(|e| e.to_string())?;
        let mut f = File::create(&out).map_err(|e| e.to_string())?;
        std::io::copy(&mut entry, &mut f).map_err(|e| format!("解压失败：{e}"))?;
    }
    let Some(m) = manifest else { cleanup_on_error(&staging); return Err("备份缺少 manifest.json。".into()); };
    if m.get("format").and_then(|v| v.as_str()) != Some(FORMAT) { cleanup_on_error(&staging); return Err("不支持的备份格式或格式版本。".into()); }
    let meta: BackupMeta = serde_json::from_value(m.get("meta").cloned().unwrap_or_default()).map_err(|_| { cleanup_on_error(&staging); "备份元数据无效。".to_string() })?;
    if !valid_kind(&meta.kind) { cleanup_on_error(&staging); return Err("备份类型无效。".into()); }
    Ok(VerifiedBackup { manifest: m, meta, staging })
}

pub fn import_backup(state: &AppState, source_zip: &Path) -> Result<BackupMeta, String> {
    let cfg = state.config();
    ensure_layout(&cfg)?;
    let mut v = extract_backup(state, source_zip)?;
    let id = format!("bak-{}-{}", compact_time(), &new_id()[..6]);
    v.meta.id = id.clone(); v.meta.created_at = now_iso(); v.meta.note = format!("导入：{}", v.meta.instance_name);
    let zip = backups_dir(state).join(format!("{id}.zip"));
    if let Err(e) = fs::copy(source_zip, &zip) { let _ = fs::remove_dir_all(&v.staging); return Err(format!("保存导入备份失败：{e}")); }
    v.meta.size_bytes = fs::metadata(&zip).map(|m| m.len()).unwrap_or(0);
    atomic_write(&backups_dir(state).join(format!("{id}.json")), &serde_json::to_vec_pretty(&v.meta).map_err(|e| e.to_string())?)?;
    let _ = fs::remove_dir_all(&v.staging);
    Ok(v.meta)
}

fn copy_clean(src: &Path, dst: &Path) -> Result<(), String> {
    if !src.exists() { return Ok(()); }
    if dst.exists() {
        // Replace only the selected category, never a user workspace.
        let parent = dst.parent().ok_or("目标路径无效")?;
        let old = parent.join(format!(".restore-old-{}", &new_id()[..8]));
        fs::rename(dst, &old).map_err(|e| format!("无法暂存旧数据：{e}"))?;
        if let Err(e) = copy_tree(src, dst, &|_| true) { let _ = fs::rename(&old, dst); return Err(e); }
        let _ = fs::remove_dir_all(&old);
    } else { copy_tree(src, dst, &|_| true)?; }
    Ok(())
}

pub fn restore_backup(state: &AppState, backup_id: &str, new_instance: bool) -> Result<ActionResult, String> {
    if backup_id.is_empty() || backup_id.contains('/') || backup_id.contains('\\') || backup_id.contains("..") { return Err("备份标识无效。".into()); }
    let cfg = state.config();
    let meta_text = fs::read_to_string(backups_dir(state).join(format!("{backup_id}.json"))).map_err(|_| "找不到该备份记录。".to_string())?;
    let meta: BackupMeta = serde_json::from_str(&meta_text).map_err(|e| e.to_string())?;
    let zip = backups_dir(state).join(format!("{backup_id}.zip"));
    let verified = extract_backup(state, &zip)?;
    let result = (|| -> Result<ActionResult, String> {
        let source_snapshot = verified.staging.join("store");
        if !new_instance {
            let guard = state.try_lock(&meta.instance_id, "该实例")?;
            let mut instance = load_raw(&cfg, &meta.instance_id).map_err(|_| "原实例已删除；请选择「恢复为新实例」。")?;
            let mut current = get_instance(&cfg, &meta.instance_id)?;
            if current.status == "running" { return Err("请先停止该实例，再恢复备份。".into()); }
            let store = PathBuf::from(&current.store_path);
            let _keep = guard;
            // Safety snapshot before overwriting an existing instance.
            let _safety = create_backup(state, &meta.instance_id, "full", "恢复前自动安全备份").map_err(|e| format!("无法创建恢复前安全备份：{e}"))?;
            match meta.kind.as_str() {
                "full" => {
                    for d in ["config", "electron", "logs"] { copy_clean(&source_snapshot.join(d), &store.join(d))?; }
                    copy_clean(&source_snapshot.join("plugins"), &store.join("plugins"))?;
                    copy_clean(&verified.staging.join("workspace"), Path::new(&current.workspace))?;
                    crate::instance::ensure_plugin_link(&store)?;
                }
                "config" => { copy_clean(&source_snapshot.join("config"), &store.join("config"))?; crate::instance::ensure_plugin_link(&store)?; }
                "plugins" => { copy_clean(&source_snapshot.join("plugins"), &store.join("plugins"))?; crate::instance::ensure_plugin_link(&store)?; },
                "workspace" => copy_clean(&verified.staging.join("workspace"), Path::new(&current.workspace))?,
                _ => return Err("不支持的备份类型。".into()),
            }
            instance.last_error = None; instance.pid = None;
            instance.history.insert(0, crate::models::HistoryEntry { action: "恢复备份".into(), version: instance.version.clone(), at: now_iso(), note: format!("{} · {}", meta.kind, meta.id) });
            let mut to_save = instance.clone();
            crate::util::atomic_write(&store.join("instance.json"), &serde_json::to_vec_pretty(&to_save).map_err(|e| e.to_string())?)?;
            let _ = &mut to_save;
            let mut updated = get_instance(&cfg, &meta.instance_id)?;
            return Ok(ActionResult { message: format!("已从备份恢复原实例「{}」。配置或插件恢复后请重新启动使其生效。", updated.name), instance: Some(updated.clone()), backup: Some(meta) });
        }
        // Restore as a brand-new independent instance. The source instance does not need to exist anymore.
        if !matches!(meta.kind.as_str(), "full" | "config" | "plugins") { return Err("工作区备份只恢复到原实例（会先创建安全备份）；不能单独克隆成新实例。".into()); }
        let source_instance = load_raw(&cfg, &meta.instance_id).ok();
        let original_ws = verified.manifest.get("workspacePath").and_then(|v| v.as_str()).map(PathBuf::from);
        // Archived legacy snapshots may pin the instance to their still-existing original project workspace.
        // Never write backup payload into that workspace; ordinary backups always get a new private directory.
        let keep_workspace = meta.kind == "full"
            && verified.manifest.get("keepWorkspace").and_then(|v| v.as_bool()).unwrap_or(false)
            && original_ws.as_ref().map(|p| p.is_dir()).unwrap_or(false);
        let id = new_id();
        let store = data_root(&cfg).join("versions").join(&id);
        let private_ws = store.join("workspace");
        let workspace = if keep_workspace { original_ws.clone().unwrap_or_else(|| private_ws.clone()) } else { private_ws.clone() };
        // Curated snapshots may carry the instance's real display name. Ordinary backups keep the explicit "- 恢复" suffix.
        let preserve_name = verified.manifest.get("preserveInstanceName").and_then(|v| v.as_bool()).unwrap_or(false);
        let preferred_name = if preserve_name { meta.instance_name.clone() } else { format!("{} - 恢复", meta.instance_name) };
        let mut name = preferred_name.clone();
        let mut n = 2;
        while crate::instance::list_instances(&cfg).iter().any(|i| i.name.eq_ignore_ascii_case(&name)) { name = format!("{} {}", preferred_name, n); n += 1; }
        let result = (|| -> Result<Instance, String> {
            fs::create_dir_all(store.join("logs")).map_err(|e| e.to_string())?;
            if !keep_workspace { fs::create_dir_all(&private_ws).map_err(|e| e.to_string())?; }
            copy_clean(&source_snapshot.join("config"), &store.join("config"))?;
            crate::instance::ensure_plugin_link(&store)?;
            rewrite_embedded_mnemon_paths(&store.join("config"))?;
            if meta.kind == "full" {
                copy_clean(&source_snapshot.join("electron"), &store.join("electron"))?;
                if !keep_workspace { copy_clean(&verified.staging.join("workspace"), &private_ws)?; }
            }
            // Self-contained legacy packages carry a compatible runtime inside store/runtime.
            // copy_clean relocates only the freshly extracted copy into this instance's private store.
            let mut embedded_exe: Option<PathBuf> = None;
            if meta.kind == "full" && source_snapshot.join("runtime").is_dir() {
                copy_clean(&source_snapshot.join("runtime"), &store.join("runtime"))?;
                embedded_exe = find_runtime_exe(&store.join("runtime"));
                if embedded_exe.is_none() { return Err("恢复包内嵌运行时不完整：未找到 DSH 主程序。".into()); }
            }
            let ws_file = store.join("config").join("storages").join("workspace.json");
            let mut rewritten = false;
            if keep_workspace {
                // The vendorized backup carries the recovered workspace registry and session ids.
                ensure_workspace_registry(&store.join("config"), &workspace)?;
                rewritten = true;
            } else if ws_file.exists() {
                if let Some(old) = original_ws.as_ref() {
                    rewritten = rewrite_workspace_registry(&store.join("config"), old, &workspace)? > 0;
                    if !rewritten {
                        // Even a config-only backup must not point its clone at another instance's workspace.
                        if let Ok(text) = fs::read_to_string(&ws_file) {
                            if let Ok(mut v) = serde_json::from_str::<serde_json::Value>(&text) {
                                let now = now_utc_millis();
                                v["tables"]["workspaces"] = serde_json::json!({ format!("ws-{}", new_id()): { "path": normalize_path(&workspace), "title": "default-workspace", "sessionIds": [], "createdAt": now, "updatedAt": now } });
                                let wid = v["tables"]["workspaces"].as_object().unwrap().keys().next().cloned().unwrap();
                                v["global"] = serde_json::json!({ "initialized": true, "workspaceIds": [wid], "archivedSessionIds": [], "pinnedSessionIds": [], "defaultWorkspaceId": wid });
                                atomic_write(&ws_file, &serde_json::to_vec_pretty(&v).map_err(|e| e.to_string())?)?;
                                rewritten = true;
                            }
                        }
                    }
                }
            }
            if !rewritten { ensure_workspace_registry(&store.join("config"), &workspace)?; }
            let has_embedded_runtime = embedded_exe.is_some();
            let runtime_path = embedded_exe
                .or_else(|| source_instance.map(|i| PathBuf::from(i.runtime_exe)).filter(|p| p.is_file()))
                .or_else(|| {
                    let versions = data_root(&cfg).join("versions");
                    fs::read_dir(versions).ok()?.flatten().map(|e| e.path()).filter(|p| p != &store).find_map(|p| find_runtime_exe(&p))
                })
                .ok_or("未找到可用的 DSH 运行时；此备份未内嵌运行时，请先通过千面安装对应版本，或使用包含兼容运行时的完整恢复包。")?;
            let runtime = runtime_path.to_string_lossy().to_string();
            let now = now_iso();
            let note = if has_embedded_runtime { format!("{} · {} · 内嵌兼容运行时", meta.kind, meta.id) } else { format!("{} · {}", meta.kind, meta.id) };
            let mut inst = Instance { id: id.clone(), name, folder: format!("versions\\{id}"), version: meta.version.clone(), source: "restore".into(), runtime_exe: runtime, workspace: workspace.to_string_lossy().to_string(), created_at: now.clone(), history: vec![crate::models::HistoryEntry { action: "恢复为新实例".into(), version: meta.version.clone(), at: now, note }], ..Default::default() };
            inst.pid = None; inst.last_error = None;
            crate::util::atomic_write(&store.join("instance.json"), &serde_json::to_vec_pretty(&inst).map_err(|e| e.to_string())?)?;
            get_instance(&cfg, &id)
        })();
        if result.is_err() { let _ = fs::remove_dir_all(&store); }
        let inst = result?;
        Ok(ActionResult { message: format!("已恢复为全新实例「{}」。启动后请检查旧插件兼容性与登录状态。", inst.name), instance: Some(inst), backup: Some(meta) })
    })();
    let _ = fs::remove_dir_all(&verified.staging);
    result
}

pub fn delete_backup(state: &AppState, backup_id: &str) -> Result<(), String> {
    if backup_id.is_empty() || backup_id.contains('/') || backup_id.contains('\\') || backup_id.contains("..") { return Err("备份标识无效。".into()); }
    let dir = backups_dir(state);
    let zip = dir.join(format!("{backup_id}.zip"));
    let json = dir.join(format!("{backup_id}.json"));
    let trash = data_root(&state.config()).join("trash").join(format!("backup-{backup_id}-{}", compact_time()));
    fs::create_dir_all(&trash).map_err(|e| e.to_string())?;
    if zip.exists() { fs::rename(&zip, trash.join(zip.file_name().unwrap())).map_err(|e| e.to_string())?; }
    if json.exists() { fs::rename(&json, trash.join(json.file_name().unwrap())).map_err(|e| e.to_string())?; }
    Ok(())
}

#[cfg(test)]
mod restore_tests {
    use super::*;
    use crate::models::Config;
    use crate::state::Inner;
    use std::collections::{HashMap, HashSet};
    use std::sync::{Arc, Mutex};

    fn fixture_state(root: &Path) -> AppState {
        let cfg = Config { data_root: root.to_string_lossy().to_string(), ..Config::default() };
        AppState(Arc::new(Inner { config: Mutex::new(cfg), ops: Mutex::new(HashSet::new()), tasks: Mutex::new(HashMap::new()) }))
    }

    fn fixture_zip(path: &Path, kind: &str, keep_workspace: bool, workspace: &Path, files: &[(&str, &[u8])]) {
        let file = File::create(path).unwrap();
        let mut zip = ZipWriter::new(file);
        let manifest = serde_json::json!({
            "format": FORMAT,
            "meta": { "id": "legacy-fixture", "instanceId": "gone-source-instance", "instanceName": "旧实例（测试）", "instanceFolder": "old", "version": "0.3.0-rc.4", "kind": kind, "createdAt": "2026-12-21T00:00:00Z", "sizeBytes": 0, "appVersion": "3.0.0", "note": "兼容包测试样本" },
            "workspacePath": workspace.to_string_lossy(),
            "sourceInstanceId": "gone-source-instance",
            "keepWorkspace": keep_workspace
        });
        zip.start_file("manifest.json", SimpleFileOptions::default()).unwrap();
        zip.write_all(&serde_json::to_vec(&manifest).unwrap()).unwrap();
        for (name, bytes) in files {
            zip.start_file(*name, SimpleFileOptions::default().compression_method(CompressionMethod::Deflated)).unwrap();
            zip.write_all(bytes).unwrap();
        }
        zip.finish().unwrap();
    }

    #[test]
    fn restores_self_contained_legacy_snapshot_without_source_instance_or_writing_original_workspace() {
        let root = std::env::temp_dir().join(format!("qianmian-legacy-restore-{}", new_id()));
        fs::create_dir_all(&root).unwrap();
        let original_ws = root.join("original-workspace");
        fs::create_dir_all(&original_ws).unwrap();
        fs::write(original_ws.join("keep-me.txt"), b"ORIGINAL").unwrap();
        let archive = root.join("legacy.zip");
        fixture_zip(&archive, "full", true, &original_ws, &[
            ("store/config/profiles/desktop/package.json", b"{}"),
            ("store/config/profiles/desktop/cordis.patch.yml", b"cliPath: '__QIANMIAN_MNEMON_CLI__'\ndataDir: '__QIANMIAN_MNEMON_DIR__'\n"),
            ("store/config/mnemon-data/bin/mnemon.exe", b"fixture-cli"),
            ("store/config/mnemon-data/data/data/default/mnemon.db", b"fixture-db"),
            ("store/electron/Local State", b"{}"),
            ("store/runtime/DeepSeek Harness.exe", b"fixture-runtime"),
            ("workspace/payload-only.txt", b"PAYLOAD"),
        ]);
        let state = fixture_state(&root.join("launcher-data"));
        let imported = import_backup(&state, &archive).unwrap();
        assert_eq!(imported.kind, "full");
        let result = restore_backup(&state, &imported.id, true).unwrap();
        let inst = result.instance.unwrap();
        let store = PathBuf::from(&inst.store_path);
        assert_eq!(fs::read(store.join("runtime").join("DeepSeek Harness.exe")).unwrap(), b"fixture-runtime");
        assert_eq!(PathBuf::from(&inst.runtime_exe), store.join("runtime").join("DeepSeek Harness.exe"));
        assert_eq!(PathBuf::from(&inst.workspace), original_ws);
        assert_eq!(fs::read(original_ws.join("keep-me.txt")).unwrap(), b"ORIGINAL");
        assert!(!original_ws.join("payload-only.txt").exists());
        assert!(!store.join("workspace").exists());
        assert_eq!(fs::read(store.join("config").join("mnemon-data").join("data/data/default/mnemon.db")).unwrap(), b"fixture-db");
        let yaml = fs::read_to_string(store.join("config").join("profiles/desktop/cordis.patch.yml")).unwrap();
        assert!(!yaml.contains("__QIANMIAN_MNEMON_"));
        assert!(yaml.contains(&store.join("config").join("mnemon-data").join("bin").join("mnemon.exe").to_string_lossy().to_string()));
        assert!(yaml.contains(&store.join("config").join("mnemon-data").to_string_lossy().to_string()));
        assert!(inst.history[0].note.contains("内嵌兼容运行时"));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn ordinary_full_backup_restores_into_private_workspace_and_copies_its_payload() {
        let root = std::env::temp_dir().join(format!("qianmian-full-restore-{}", new_id()));
        fs::create_dir_all(&root).unwrap();
        let archive = root.join("full.zip");
        fixture_zip(&archive, "full", false, &root.join("missing-source-workspace"), &[
            ("store/config/profiles/desktop/package.json", b"{}"),
            ("store/electron/Local State", b"{}"),
            ("store/runtime/deepseek-harness.exe", b"fixture-runtime"),
            ("workspace/hello.txt", b"PRIVATE"),
        ]);
        let state = fixture_state(&root.join("launcher-data"));
        let imported = import_backup(&state, &archive).unwrap();
        let result = restore_backup(&state, &imported.id, true).unwrap();
        let inst = result.instance.unwrap();
        let store = PathBuf::from(&inst.store_path);
        assert_eq!(PathBuf::from(&inst.workspace), store.join("workspace"));
        assert_eq!(fs::read(store.join("workspace").join("hello.txt")).unwrap(), b"PRIVATE");
        assert_eq!(PathBuf::from(&inst.runtime_exe), store.join("runtime").join("deepseek-harness.exe"));
        let registry = fs::read_to_string(store.join("config").join("storages").join("workspace.json")).unwrap();
        assert!(registry.to_lowercase().contains(&store.join("workspace").to_string_lossy().to_lowercase().replace('\\', "\\\\")) || registry.to_lowercase().contains(&store.join("workspace").to_string_lossy().to_lowercase()));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn workspace_only_backup_still_requires_original_instance() {
        let root = std::env::temp_dir().join(format!("qianmian-workspace-restore-{}", new_id()));
        fs::create_dir_all(&root).unwrap();
        let archive = root.join("ws.zip");
        fixture_zip(&archive, "workspace", false, &root.join("ws"), &[("workspace/a.txt", b"A")]);
        let state = fixture_state(&root.join("launcher-data"));
        let imported = import_backup(&state, &archive).unwrap();
        let err = restore_backup(&state, &imported.id, true).unwrap_err();
        assert!(err.contains("不能单独克隆"));
        let _ = fs::remove_dir_all(&root);
    }

}
