use crate::models::{Config, DownloadTask};
use crate::util::atomic_write;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};

/// Per-download cooperative controls. The worker polls these between small reads,
/// so pausing stops network traffic promptly and resumes from the last written byte.
#[derive(Default)]
pub struct DownloadControl {
    pub pause: AtomicBool,
    pub cancel: AtomicBool,
}

pub struct Inner {
    pub config: Mutex<Config>,
    pub ops: Mutex<HashSet<String>>,
    pub tasks: Mutex<HashMap<String, DownloadTask>>,
    pub controls: Mutex<HashMap<String, Arc<DownloadControl>>>,
}

#[derive(Clone)]
pub struct AppState(pub Arc<Inner>);

impl AppState {
    pub fn load() -> Result<Self, String> {
        let cfg = load_config()?;
        Ok(Self(Arc::new(Inner {
            config: Mutex::new(cfg),
            ops: Mutex::new(HashSet::new()),
            tasks: Mutex::new(HashMap::new()),
            controls: Mutex::new(HashMap::new()),
        })))
    }

    pub fn config(&self) -> Config {
        self.0.config.lock().unwrap().clone()
    }

    pub fn update_config(&self, next: Config) -> Result<(), String> {
        save_config(&next)?;
        *self.0.config.lock().unwrap() = next;
        Ok(())
    }
}

pub fn config_file() -> PathBuf {
    if let Ok(dir) = std::env::var("QIANMIAN_DSH_CONFIG_DIR") {
        return PathBuf::from(dir).join("LauncherConfig.json");
    }
    dirs::data_local_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join("QianmianDSH")
        .join("LauncherConfig.json")
}

pub fn load_config() -> Result<Config, String> {
    let path = config_file();
    if path.exists() {
        let text = fs::read_to_string(&path).map_err(|e| format!("读取启动器配置失败：{e}"))?;
        let mut cfg: Config = serde_json::from_str(&text).map_err(|e| format!("启动器配置格式损坏：{e}"))?;
        if cfg.data_root.trim().is_empty() {
            cfg.data_root = Config::default().data_root;
        }
        if cfg.stop_timeout_seconds < 2 || cfg.stop_timeout_seconds > 120 {
            cfg.stop_timeout_seconds = 8;
        }
        return Ok(cfg);
    }
    let cfg = Config::default();
    save_config(&cfg)?;
    Ok(cfg)
}

pub fn save_config(cfg: &Config) -> Result<(), String> {
    let bytes = serde_json::to_vec_pretty(cfg).map_err(|e| e.to_string())?;
    atomic_write(&config_file(), &bytes)
}

pub fn data_root(cfg: &Config) -> PathBuf {
    PathBuf::from(&cfg.data_root)
}

pub fn ensure_layout(cfg: &Config) -> Result<(), String> {
    let root = data_root(cfg);
    for dir in ["instances", "backups", "downloads", "shared", "logs"] {
        fs::create_dir_all(root.join(dir)).map_err(|e| format!("无法创建数据目录：{e}"))?;
    }
    // Fail early with a readable message when the selected drive is read-only.
    let probe = root.join("logs").join(".write-test");
    fs::write(&probe, b"ok").map_err(|e| format!("数据目录不可写：{e}"))?;
    let _ = fs::remove_file(probe);
    Ok(())
}

/// RAII lock: one mutating operation per instance, and downloads serialize per task id.
pub struct OpGuard {
    pub key: String,
    ops: Arc<Inner>,
}

impl Drop for OpGuard {
    fn drop(&mut self) {
        let mut set = self.ops.ops.lock().unwrap();
        set.remove(&self.key);
    }
}

// Keep an Arc to Inner without exposing it as a second state implementation.
impl std::ops::Deref for AppState {
    type Target = Inner;
    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl AppState {
    pub fn try_lock(&self, key: &str, label: &str) -> Result<OpGuard, String> {
        let mut set = self.0.ops.lock().unwrap();
        if !set.insert(key.to_string()) {
            return Err(format!("{label} 正在执行另一个操作，请稍候。"));
        }
        Ok(OpGuard { key: key.to_string(), ops: self.0.clone() })
    }
}
