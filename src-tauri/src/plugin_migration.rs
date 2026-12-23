//! Carry an installed Qianmian instance's plugin environment into a new instance.
//!
//! This is deliberately separate from generic DSH installs: the source is only trusted as a
//! Qianmian instance after its layout and `instance.json` runtime path have both been verified.

use crate::progress::ProgressReporter;
use crate::util::{atomic_write, copy_tree_observed, normalize_path, same_path};
use serde_json::Value;
use std::fs;
use std::path::{Path, PathBuf};

const PROGRESS_TITLE: &str = "正在迁移实例插件…";

#[derive(Clone, Debug)]
pub(crate) struct QianmianPluginSource {
    pub config: PathBuf,
    pub profile: PathBuf,
}

#[derive(Clone, Debug, Default)]
pub(crate) struct PluginMigration {
    pub files: u64,
    pub packages: usize,
    pub path_refs: usize,
    pub relocated_links: usize,
}

/// `normalize_path` keeps the verbatim prefix returned by `canonicalize` on Windows.
/// Configuration files, on the other hand, contain ordinary drive-letter paths.
fn plain_path(path: &Path) -> PathBuf {
    let normalized = normalize_path(path);
    if let Some(rest) = normalized.strip_prefix(r"\\?\") {
        PathBuf::from(rest)
    } else {
        PathBuf::from(normalized)
    }
}

/// Recognize a Qianmian instance without executing or probing the selected program.
/// An arbitrary `DeepSeek Harness.exe`, including a standalone copy, returns `None`.
pub(crate) fn detect_qianmian_plugin_source(runtime_exe: &Path) -> Option<QianmianPluginSource> {
    let runtime = plain_path(&fs::canonicalize(runtime_exe).ok()?);
    if !runtime.is_file() {
        return None;
    }
    let runtime_dir = runtime.parent()?;
    if !runtime_dir
        .file_name()?
        .to_string_lossy()
        .eq_ignore_ascii_case("runtime")
    {
        return None;
    }
    let store = runtime_dir.parent()?.to_path_buf();
    let raw = fs::read_to_string(store.join("instance.json")).ok()?;
    let metadata: Value = serde_json::from_str(&raw).ok()?;
    let declared = Path::new(metadata.get("runtimeExe")?.as_str()?);
    let declared = plain_path(&fs::canonicalize(declared).ok()?);
    if !same_path(&declared, &runtime) {
        return None;
    }
    let config = store.join("config");
    let profile = config.join("profiles").join("desktop");
    if !profile.join("package.json").is_file() || !profile.join("node_modules").is_dir() {
        return None;
    }
    Some(QianmianPluginSource {
        config,
        profile,
    })
}

/// Relocate absolute occurrences of the source config directory in copied text.
fn relocate_config_text(
    text: &str,
    source_config: &Path,
    target_config: &Path,
) -> (String, usize) {
    let src = normalize_path(source_config);
    let dst = normalize_path(target_config);
    if src.is_empty() || dst.is_empty() || src.eq_ignore_ascii_case(&dst) {
        return (text.to_string(), 0);
    }
    let pairs = [
        (src.clone(), dst.clone()),
        (src.replace('\\', "/"), dst.replace('\\', "/")),
        (src.replace('\\', "\\\\"), dst.replace('\\', "\\\\")),
    ];
    let mut rewritten = text.to_string();
    let mut replacements = 0usize;
    for (old, new) in pairs {
        let hits = rewritten.matches(&old).count();
        if hits > 0 {
            rewritten = rewritten.replace(&old, &new);
            replacements += hits;
        }
    }
    (rewritten, replacements)
}

/// Replace development-machine `link:` specs with paths into the new instance's own plugins.
/// The real package files were already copied; this only makes the copied manifest and lockfile
/// consistent so a later package-manager operation never relinks to the source workspace.
fn normalize_local_links(profile: &Path, target_store: &Path) -> Result<(usize, usize), String> {
    let manifest_path = profile.join("package.json");
    let raw = fs::read_to_string(&manifest_path)
        .map_err(|e| format!("读取源插件清单失败：{e}"))?;
    let mut manifest: Value =
        serde_json::from_str(&raw).map_err(|e| format!("解析源插件清单失败：{e}"))?;
    let dependencies = manifest
        .get("dependencies")
        .and_then(Value::as_object)
        .map(|deps| deps.len())
        .unwrap_or(0);
    let plugins = target_store.join("plugins").join("node_modules");
    let mut replacements: Vec<(String, String)> = Vec::new();
    if let Some(deps) = manifest.get_mut("dependencies").and_then(Value::as_object_mut) {
        for (name, value) in deps.iter_mut() {
            let Some(spec) = value.as_str().map(str::to_owned) else {
                continue;
            };
            let Some(old_target) = spec.strip_prefix("link:") else {
                continue;
            };
            if !Path::new(old_target).is_absolute() || !plugins.join(name).is_dir() {
                continue;
            }
            let new_spec = format!("link:../../../plugins/node_modules/{name}");
            replacements.push((spec, new_spec.clone()));
            *value = Value::String(new_spec);
        }
    }
    if replacements.is_empty() {
        return Ok((0, dependencies));
    }
    let mut manifest_bytes = serde_json::to_vec_pretty(&manifest)
        .map_err(|e| format!("生成插件清单失败：{e}"))?;
    manifest_bytes.push(b'\n');
    atomic_write(&manifest_path, &manifest_bytes)?;

    let lock_path = profile.join("pnpm-lock.yaml");
    if lock_path.is_file() {
        let mut lock = fs::read_to_string(&lock_path)
            .map_err(|e| format!("读取源插件依赖锁失败：{e}"))?;
        let mut changed = 0usize;
        for (old, new) in &replacements {
            let hits = lock.matches(old).count();
            if hits > 0 {
                lock = lock.replace(old, new);
                changed += hits;
            }
        }
        if changed > 0 {
            atomic_write(&lock_path, lock.as_bytes())?;
        }
    }
    Ok((replacements.len(), dependencies))
}

/// Copy inherited plugins into `target_store` and prepare their private configuration.
/// The caller owns target creation/rollback; on error the incomplete target is removed there.
pub(crate) fn migrate_plugin_environment(
    source: &QianmianPluginSource,
    target_store: &Path,
    progress: &ProgressReporter,
) -> Result<PluginMigration, String> {
    let target_config = target_store.join("config");
    let target_profile = target_config.join("profiles").join("desktop");
    let target_plugins = target_store.join("plugins").join("node_modules");
    if !target_plugins.is_dir() {
        return Err("目标插件目录尚未准备完成，已取消迁移。".into());
    }
    if fs::read_dir(&target_plugins)
        .map_err(|e| format!("读取目标插件目录失败：{e}"))?
        .next()
        .is_some()
    {
        return Err("目标插件目录不是空目录，已取消迁移。".into());
    }

    let mut result = PluginMigration::default();
    progress.working(PROGRESS_TITLE, "正在复制已安装的插件包…");
    {
        let mut files = 0u64;
        let mut on_file = |_path: &Path| {
            files = files.saturating_add(1);
            if files % 64 == 0 {
                let detail = format!("已复制 {files} 个插件文件");
                progress.tick(PROGRESS_TITLE, &detail);
            }
        };
        copy_tree_observed(
            &source.profile.join("node_modules"),
            &target_plugins,
            &|_| true,
            &mut on_file,
        )
        .map_err(|e| format!("迁移插件包失败：{e}"))?;
        result.files = result.files.saturating_add(files);
    }

    progress.working(PROGRESS_TITLE, "正在迁移插件清单与设置…");
    let source_profile = source.profile.clone();
    let metadata_filter = move |path: &Path| {
        let is_node_modules = path
            .file_name()
            .map(|name| name.to_string_lossy().eq_ignore_ascii_case("node_modules"))
            .unwrap_or(false);
        let is_top_level = path.parent().map(|p| same_path(p, &source_profile)).unwrap_or(false);
        !(is_node_modules && is_top_level)
    };
    let mut metadata_files = 0u64;
    let mut on_metadata = |_path: &Path| {
        metadata_files = metadata_files.saturating_add(1);
        if metadata_files % 8 == 0 {
            let detail = format!("已迁移 {metadata_files} 个设置文件");
            progress.tick(PROGRESS_TITLE, &detail);
        }
    };
    copy_tree_observed(
        &source.profile,
        &target_profile,
        &metadata_filter,
        &mut on_metadata,
    )
    .map_err(|e| format!("迁移插件设置失败：{e}"))?;
    result.files = result.files.saturating_add(metadata_files);

    for name in [".credentials.yaml", ".credentials.yml"] {
        let from = source.config.join(name);
        if from.is_file() {
            fs::copy(&from, target_config.join(name))
                .map_err(|e| format!("迁移实例账号凭据失败：{e}"))?;
            result.files = result.files.saturating_add(1);
        }
    }

    let memory_data = source.config.join("mnemon-data");
    if memory_data.is_dir() {
        progress.working(PROGRESS_TITLE, "正在迁移记忆插件的程序与数据…");
        let mut files = 0u64;
        let mut on_file = |_path: &Path| {
            files = files.saturating_add(1);
            if files % 8 == 0 {
                let detail = format!("已迁移 {files} 个记忆插件文件");
                progress.tick(PROGRESS_TITLE, &detail);
            }
        };
        copy_tree_observed(
            &memory_data,
            &target_config.join("mnemon-data"),
            &|_| true,
            &mut on_file,
        )
        .map_err(|e| format!("迁移记忆插件数据失败：{e}"))?;
        result.files = result.files.saturating_add(files);
    }

    let patch_path = target_profile.join("cordis.patch.yml");
    if patch_path.is_file() {
        let raw = fs::read_to_string(&patch_path)
            .map_err(|e| format!("读取待迁移的插件设置失败：{e}"))?;
        let (rewritten, replacements) = relocate_config_text(&raw, &source.config, &target_config);
        if replacements > 0 {
            atomic_write(&patch_path, rewritten.as_bytes())?;
            result.path_refs = replacements;
        }
    }

    let (relocated_links, packages) = normalize_local_links(&target_profile, target_store)?;
    result.relocated_links = relocated_links;
    result.packages = packages;
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::util::new_id;
    use serde_json::json;
    use std::sync::Arc;

    struct Scratch(PathBuf);

    impl Scratch {
        fn new(name: &str) -> Self {
            let root = Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("target")
                .join("qianmian-plugin-tests")
                .join(format!("{name}-{}", new_id()));
            fs::create_dir_all(&root).unwrap();
            Self(root)
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn write(path: &Path, bytes: impl AsRef<[u8]>) {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(path, bytes).unwrap();
    }

    fn source_fixture(root: &Path) -> (PathBuf, QianmianPluginSource) {
        let store = root.join("source-instance");
        let runtime = store.join("runtime").join("DeepSeek Harness.exe");
        write(&runtime, b"MZ-fixture-runtime");
        let config = store.join("config");
        let profile = config.join("profiles").join("desktop");
        write(
            &profile.join("package.json"),
            r#"{
  "name": "desktop",
  "private": true,
  "dependencies": {
    "@local/dafeiyu-balance": "link:D:/dev/dafeiyu-balance",
    "@official/plugin": "^1.2.3"
  }
}
"#,
        );
        write(
            &profile.join("pnpm-lock.yaml"),
            "lockfileVersion: '9.0'\nimporters:\n  desktop:\n    dependencies:\n      '@local/dafeiyu-balance':\n        specifier: link:D:/dev/dafeiyu-balance\n        version: link:D:/dev/dafeiyu-balance\n      '@official/plugin':\n        specifier: ^1.2.3\n        version: 1.2.3\n",
        );
        let src = normalize_path(&config);
        let patch = format!(
            "plugins:\n  '@local/mnemon':\n    cliPath: \"{src}\\\\mnemon-data\\\\bin\\\\mnemon.exe\"\n    dataDir: '{}/mnemon-data'\n    escaped: \"{}\\\\mnemon-data\"\n",
            src.replace('\\', "/"),
            src.replace('\\', "\\\\")
        );
        write(&profile.join("cordis.patch.yml"), patch);
        write(
            &profile.join("node_modules").join("@local").join("dafeiyu-balance").join("index.js"),
            b"export const balance = true;\n",
        );
        write(
            &profile.join("node_modules").join("@official").join("plugin").join("index.js"),
            b"export const official = true;\n",
        );
        let private_dir = profile.join("runtime-only");
        write(&private_dir.join("cache.bin"), b"not part of the plugin manifest");
        write(
            &store.join("instance.json"),
            json!({"runtimeExe": runtime.to_string_lossy()}).to_string(),
        );
        write(&config.join(".credentials.yaml"), b"fixture-credential: keep-private\n");
        write(&config.join("mnemon-data").join("bin").join("mnemon.exe"), b"MZ-memory-runner");
        write(&config.join("mnemon-data").join("data").join("default.db"), b"memory-db-fixture");
        for excluded in [
            "sessions/chat.json",
            "storages/ui.json",
            "logs/runtime.log",
            "ds-harness-remote/identity.json",
            ".workbuddy-device.json",
            "workspace/private.txt",
        ] {
            write(&config.join(excluded), b"must-not-be-copied");
        }
        let source = QianmianPluginSource { config, profile };
        (runtime, source)
    }

    fn target_fixture(root: &Path) -> PathBuf {
        let store = root.join("new-instance");
        fs::create_dir_all(store.join("plugins").join("node_modules")).unwrap();
        fs::create_dir_all(store.join("config").join("profiles").join("desktop")).unwrap();
        store
    }

    #[test]
    fn recognizes_only_a_verified_qianmian_instance_runtime() {
        let scratch = Scratch::new("detect");
        let (runtime, source) = source_fixture(&scratch.0);
        let detected = detect_qianmian_plugin_source(&runtime).expect("instance runtime must be recognized");
        assert!(same_path(&detected.config, &source.config));
        assert!(same_path(&detected.profile, &source.profile));

        // An executable copied out of its runtime layout is an ordinary generic DSH program.
        let standalone = scratch.0.join("standalone").join("runtime").join("DeepSeek Harness.exe");
        write(&standalone, b"MZ-standalone");
        assert!(detect_qianmian_plugin_source(&standalone).is_none());

        // A runtime-shaped directory with mismatched instance metadata is not trusted either.
        let store = runtime.parent().unwrap().parent().unwrap();
        let other = store.join("runtime").join("Other.exe");
        write(&other, b"MZ-other");
        write(
            &store.join("instance.json"),
            json!({"runtimeExe": other.to_string_lossy()}).to_string(),
        );
        assert!(detect_qianmian_plugin_source(&runtime).is_none());
        assert!(detect_qianmian_plugin_source(&scratch.0.join("missing.exe")).is_none());
    }

    #[test]
    fn migrates_plugins_private_runtime_and_relocates_configuration() {
        let scratch = Scratch::new("migrate");
        let (_runtime, source) = source_fixture(&scratch.0);
        let original_patch = fs::read(&source.profile.join("cordis.patch.yml")).unwrap();
        let target = target_fixture(&scratch.0);
        let summary = migrate_plugin_environment(&source, &target, &Arc::new(ProgressReporter::silent("test")))
            .expect("migration should succeed");

        assert_eq!(summary.packages, 2);
        assert_eq!(summary.relocated_links, 1);
        assert_eq!(summary.path_refs, 3);
        assert_eq!(summary.files, 9);
        let target_profile = target.join("config").join("profiles").join("desktop");
        let copied_plugin = target.join("plugins").join("node_modules").join("@local").join("dafeiyu-balance").join("index.js");
        assert!(copied_plugin.is_file());
        assert!(!fs::symlink_metadata(&copied_plugin).unwrap().file_type().is_symlink());
        assert!(target_profile.join("package.json").is_file());
        assert!(!target_profile.join("node_modules").exists());
        // Only the linked package directory is handled separately; other profile metadata stays with the profile.
        assert!(target_profile.join("runtime-only").join("cache.bin").is_file());
        for excluded in [
            "sessions/chat.json",
            "storages/ui.json",
            "logs/runtime.log",
            "ds-harness-remote/identity.json",
            ".workbuddy-device.json",
            "workspace/private.txt",
        ] {
            assert!(!target.join("config").join(excluded).exists(), "unexpected copy: {excluded}");
        }
        assert!(target.join("config").join(".credentials.yaml").is_file());
        assert!(target.join("config").join("mnemon-data").join("bin").join("mnemon.exe").is_file());
        assert!(target.join("config").join("mnemon-data").join("data").join("default.db").is_file());

        let manifest: Value = serde_json::from_str(&fs::read_to_string(target_profile.join("package.json")).unwrap()).unwrap();
        assert_eq!(manifest["dependencies"]["@local/dafeiyu-balance"], "link:../../../plugins/node_modules/@local/dafeiyu-balance");
        assert_eq!(manifest["dependencies"]["@official/plugin"], "^1.2.3");
        let lock = fs::read_to_string(target_profile.join("pnpm-lock.yaml")).unwrap();
        assert!(!lock.contains("D:/dev/dafeiyu-balance"));
        assert_eq!(lock.matches("link:../../../plugins/node_modules/@local/dafeiyu-balance").count(), 2);
        let patch = fs::read_to_string(target_profile.join("cordis.patch.yml")).unwrap();
        let old_config = normalize_path(&source.config);
        let new_config = normalize_path(&target.join("config"));
        assert!(!patch.contains(&old_config));
        assert!(!patch.contains(&old_config.replace('\\', "/")));
        assert!(!patch.contains(&old_config.replace('\\', "\\\\")));
        assert_eq!(patch.matches(&new_config.as_str()).count(), 1);
        assert_eq!(patch.matches(&new_config.replace('\\', "\\\\")).count(), 1);
        assert_eq!(patch.matches(&new_config.replace('\\', "/")).count(), 1);

        // Rehoming is confined to the copy; the running source instance is read-only.
        assert_eq!(fs::read(source.profile.join("cordis.patch.yml")).unwrap(), original_patch);
        assert!(fs::read_to_string(source.profile.join("package.json")).unwrap().contains("link:D:/dev/dafeiyu-balance"));
        assert!(source.config.join("sessions").join("chat.json").is_file());
    }

    #[test]
    fn refuses_to_mix_with_an_already_populated_target_plugins_directory() {
        let scratch = Scratch::new("nonempty");
        let (_runtime, source) = source_fixture(&scratch.0);
        let target = target_fixture(&scratch.0);
        write(&target.join("plugins").join("node_modules").join("existing.txt"), b"keep");
        let error = migrate_plugin_environment(&source, &target, &Arc::new(ProgressReporter::silent("test"))).unwrap_err();
        assert!(error.contains("不是空目录"));
        assert!(!target.join("config").join("mnemon-data").exists());
        assert_eq!(fs::read(target.join("plugins").join("node_modules").join("existing.txt")).unwrap(), b"keep");
    }
}
