//! Official DeepSeek Harness EXE semantics.
//!
//! 千面 does not patch, repackage, or adapt the official program tree.
//! It only uses the official installer (`/S /D=`) and the two official
//! isolation inputs: `DSH_HOME` and `--user-data-dir`.

use crate::progress::ProgressReporter;
use crate::util::{atomic_write, normalize_path};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::fs;
use std::io::Read;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;

pub const OFFICIAL_EXE_NAME: &str = "DeepSeek Harness.exe";
pub const RECEIPT_NAME: &str = ".official.json";

#[derive(Clone, Debug, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct OfficialReceipt {
    pub version: String,
    pub installer_name: String,
    pub installer_sha256: String,
    pub installed_at: String,
    pub exe: String,
}

/// Resolve the official executable from an installed program root or an exe path.
pub fn find_official_exe(path: &Path) -> Option<PathBuf> {
    if path.is_file() {
        let name = path.file_name()?.to_string_lossy().to_lowercase();
        if name == OFFICIAL_EXE_NAME.to_lowercase() {
            return Some(path.to_path_buf());
        }
        return None;
    }
    if !path.is_dir() { return None; }
    let direct = path.join(OFFICIAL_EXE_NAME);
    if direct.is_file() { return Some(direct); }
    // Case-insensitive fallback for filesystems preserving installer casing.
    if let Ok(entries) = fs::read_dir(path) {
        for entry in entries.flatten() {
            let p = entry.path();
            if p.is_file() && p.file_name().and_then(|s| s.to_str()).map(|s| s.eq_ignore_ascii_case(OFFICIAL_EXE_NAME)).unwrap_or(false) {
                return Some(p);
            }
        }
    }
    None
}

pub fn read_receipt(root: &Path) -> Option<OfficialReceipt> {
    let text = fs::read_to_string(root.join(RECEIPT_NAME)).ok()?;
    serde_json::from_str(&text).ok()
}

pub fn write_receipt(root: &Path, receipt: &OfficialReceipt) -> Result<(), String> {
    atomic_write(&root.join(RECEIPT_NAME), &serde_json::to_vec_pretty(receipt).map_err(|e| e.to_string())?)
}

pub fn sha256_file(path: &Path) -> Result<String, String> {
    let mut file = fs::File::open(path).map_err(|e| format!("无法打开文件：{e}"))?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 1024 * 1024];
    loop {
        let n = file.read(&mut buf).map_err(|e| format!("读取文件失败：{e}"))?;
        if n == 0 { break; }
        hasher.update(&buf[..n]);
    }
    Ok(format!("{:x}", hasher.finalize()))
}

/// Get a short 8.3 path so NSIS `/D=<path>` works even when data_root contains spaces.
fn short_path(path: &Path) -> PathBuf {
    use windows_sys::Win32::Storage::FileSystem::GetShortPathNameW;
    let wide: Vec<u16> = path.to_string_lossy().encode_utf16().chain(std::iter::once(0)).collect();
    let mut buf = vec![0u16; wide.len() + 32];
    let len = unsafe { GetShortPathNameW(wide.as_ptr(), buf.as_mut_ptr(), buf.len() as u32) } as usize;
    if len > 0 && len < buf.len() {
        let short = String::from_utf16_lossy(&buf[..len]);
        if Path::new(&short).exists() { return PathBuf::from(short); }
    }
    path.to_path_buf()
}

/// Run the official NSIS installer silently into `target_root` (never into Program Files).
pub fn install_official_exe(installer: &Path, version: &str, target_root: &Path, progress: &ProgressReporter) -> Result<PathBuf, String> {
    if !installer.is_file() { return Err("官方安装包不存在。".into()); }
    if target_root.exists() {
        fs::remove_dir_all(target_root).map_err(|e| format!("清理旧版本目录失败：{e}"))?;
    }
    fs::create_dir_all(target_root.parent().unwrap_or(target_root)).map_err(|e| e.to_string())?;
    let short = short_path(target_root);
    progress.phase(96.0, "正在安装官方程序", "正在执行官方安装程序（静默安装到千面下载目录）…");
    let out = Command::new(installer)
        .arg("/S")
        .arg(format!("/D={}", short.to_string_lossy()))
        .creation_flags(0x0800_0000) // CREATE_NO_WINDOW
        .output()
        .map_err(|e| format!("无法启动官方安装程序：{e}"))?;
    if !out.status.success() {
        return Err(format!("官方安装程序退出码 {}：{}", out.status.code().unwrap_or(-1), String::from_utf8_lossy(&out.stderr).trim()));
    }
    let exe = find_official_exe(target_root).ok_or("官方安装完成，但未在下载目录中找到 DeepSeek Harness.exe。")?;
    let receipt = OfficialReceipt {
        version: version.to_string(),
        installer_name: installer.file_name().unwrap_or_default().to_string_lossy().to_string(),
        installer_sha256: sha256_file(installer).unwrap_or_default(),
        installed_at: crate::util::now_iso(),
        exe: normalize_path(&exe),
    };
    write_receipt(target_root, &receipt)?;
    Ok(exe)
}

/// Official DSH_HOME on this machine, used as the default plugin inheritance source.
pub fn default_official_home() -> Option<PathBuf> {
    dirs::home_dir().map(|h| h.join(".dsh")).filter(|p| p.is_dir())
}

pub fn profile_dir(dsh_home: &Path) -> PathBuf { dsh_home.join("profiles").join("desktop") }

/// Copy an official `profiles/desktop` tree verbatim (no BOM rewrite, no junction).
pub fn copy_profile_dir(src: &Path, dst: &Path) -> Result<(), String> {
    let src = if src.join("profiles").join("desktop").is_dir() { profile_dir(src) } else { src.to_path_buf() };
    if !src.join("package.json").is_file() { return Err("来源目录不是有效的官方插件配置（缺少 package.json）。".into()); }
    if dst.exists() { fs::remove_dir_all(dst).map_err(|e| format!("清理目标插件目录失败：{e}"))?; }
    fs::create_dir_all(dst).map_err(|e| e.to_string())?;
    copy_tree(&src, dst)?;
    sanitize_copied_profile_dir(dst);
    Ok(())
}

/// Remove pnpm metadata that contains the source machine's absolute virtual-store path.
/// Without this, `dsh plugin add` inside a copied instance fails with
/// `[ERR_PNPM_UNEXPECTED_VIRTUAL_STORE]`. The installed packages themselves are kept.
pub fn sanitize_copied_profile(dsh_home: &Path) {
    sanitize_copied_profile_dir(&profile_dir(dsh_home));
}

pub fn sanitize_copied_profile_dir(profile: &Path) {
    let nm = profile.join("node_modules");
    for stale in [".modules.yaml", ".pnpm-workspace-state-v1.json"] {
        let _ = fs::remove_file(nm.join(stale));
    }
    // pnpm rebuilds these metadata files on the next `dsh plugin add`, pointing at the
    // current virtual store. Keep the installed `.pnpm` packages themselves.
}

fn copy_tree(src: &Path, dst: &Path) -> Result<(), String> {
    for entry in fs::read_dir(src).map_err(|e| format!("读取插件目录失败：{e}"))? {
        let entry = entry.map_err(|e| e.to_string())?;
        let name = entry.file_name();
        let sp = entry.path();
        let dp = dst.join(&name);
        let ft = entry.file_type().map_err(|e| e.to_string())?;
        if ft.is_symlink() {
            // pnpm symlinks are recreated as directory copies inside the instance.
            if let Ok(target) = fs::read_link(&sp) {
                let target = if target.is_absolute() { target } else { sp.parent().unwrap_or(src).join(target) };
                if target.is_dir() { copy_tree(&target, &dp)?; continue; }
                if target.is_file() { fs::copy(&target, &dp).map_err(|e| e.to_string())?; continue; }
            }
        } else if ft.is_dir() {
            fs::create_dir_all(&dp).map_err(|e| e.to_string())?;
            copy_tree(&sp, &dp)?;
        } else if ft.is_file() {
            fs::copy(&sp, &dp).map_err(|e| format!("复制插件文件失败：{e}"))?;
        }
    }
    Ok(())
}

/// Write the minimal official profile files (UTF-8 without BOM, matching official defaults).
pub fn seed_empty_profile(dsh_home: &Path) -> Result<(), String> {
    let dir = profile_dir(dsh_home);
    fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let package = r#"{
  "name": "dsh-profile-desktop",
  "private": true,
  "dependencies": {},
  "dsh": {
    "profile": {
      "bundles": [
        "@deepseek-ai/dsh-base",
        "@deepseek-ai/dsh-web-app",
        "@deepseek-ai/dsh-desktop-host"
      ]
    }
  }
}
"#;
    let workspace = "packages:\n  - .\n\nnodeLinker: hoisted\nautoInstallPeers: false\n";
    let cordis = "# dsh profile root — an empty entry list. The tree is composed as patches.\n[]\n";
    let patch = "# Your patch layer for this dsh profile, applied after every bundle layer.\n[]\n";
    for (name, content) in [("package.json", package), ("pnpm-workspace.yaml", workspace), ("cordis.yml", cordis), ("cordis.patch.yml", patch)] {
        atomic_write(&dir.join(name), content.as_bytes())?;
    }
    Ok(())
}

/// Prepare an instance's official profile: inherit from an explicit source, the
/// machine's official `~/.dsh`, or seed the official defaults.
pub fn prepare_profile(dsh_home: &Path, inherit: bool, explicit_source: Option<&Path>) -> Result<String, String> {
    if let Some(src) = explicit_source {
        copy_profile_dir(src, &profile_dir(dsh_home))?;
        return Ok(format!("已继承插件配置：{}", normalize_path(src)));
    }
    if inherit {
        if let Some(home) = default_official_home() {
            let src = profile_dir(&home);
            if src.join("package.json").is_file() {
                copy_profile_dir(&home, &profile_dir(dsh_home))?;
                return Ok("已继承本机官方 DSH 已安装插件".into());
            }
        }
    }
    seed_empty_profile(dsh_home)?;
    Ok("已创建空白官方插件配置".into())
}

/// Resolve a version string from an official installer filename such as
/// `deepseek-harness-0.3.0-rc.4-win-x64.exe`.
pub fn version_from_installer_name(name: &str) -> Option<String> {
    let lower = name.to_ascii_lowercase();
    let stem = lower.trim_end_matches(".exe");
    let rest = stem.strip_prefix("deepseek-harness-")?;
    let ver = rest.strip_suffix("-win-x64").or_else(|| rest.strip_suffix("-win-x86"))?;
    if ver.is_empty() || !ver.chars().all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-') { return None; }
    Some(ver.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn version_from_installer_name_parses_official_asset() {
        assert_eq!(version_from_installer_name("deepseek-harness-0.3.0-rc.4-win-x64.exe").as_deref(), Some("0.3.0-rc.4"));
        assert_eq!(version_from_installer_name("dsh-latest-windows-x64.exe"), None);
        assert_eq!(version_from_installer_name("../../evil.exe"), None);
    }

    #[test]
    fn seed_profile_has_no_bom() {
        let base = std::env::temp_dir().join(format!("qm-official-test-{}", uuid::Uuid::new_v4()));
        let home = base.join("home");
        seed_empty_profile(&home).unwrap();
        for name in ["package.json", "pnpm-workspace.yaml", "cordis.yml", "cordis.patch.yml"] {
            let bytes = fs::read(profile_dir(&home).join(name)).unwrap();
            assert!(!bytes.starts_with(&[0xEF, 0xBB, 0xBF]), "{name} has UTF-8 BOM");
        }
        let manifest: serde_json::Value = serde_json::from_slice(&fs::read(profile_dir(&home).join("package.json")).unwrap()).unwrap();
        assert_eq!(manifest["dsh"]["profile"]["bundles"].as_array().unwrap().len(), 3);
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn sanitize_copied_profile_drops_stale_pnpm_virtual_store_metadata() {
        let base = std::env::temp_dir().join(format!("qm-sanitize-test-{}", uuid::Uuid::new_v4()));
        let nm = profile_dir(&base).join("node_modules");
        fs::create_dir_all(nm.join(".pnpm")).unwrap();
        fs::create_dir_all(nm.join("dshmarket")).unwrap();
        fs::write(nm.join(".modules.yaml"), b"virtualStoreDir: C:\\Users\\Administrator\\.dsh\\...").unwrap();
        fs::write(nm.join(".pnpm-workspace-state-v1.json"), b"{}").unwrap();
        fs::write(nm.join("dshmarket").join("package.json"), b"{\"name\":\"dshmarket\"}").unwrap();
        sanitize_copied_profile(&base);
        assert!(!nm.join(".modules.yaml").exists());
        assert!(!nm.join(".pnpm-workspace-state-v1.json").exists());
        assert!(nm.join(".pnpm").is_dir());
        assert!(nm.join("dshmarket").join("package.json").is_file());
        let _ = fs::remove_dir_all(&base);
    }
}
