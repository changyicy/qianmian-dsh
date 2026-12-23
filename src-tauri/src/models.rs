use serde::{Deserialize, Serialize};

pub const OFFICIAL_GITHUB_REPO: &str = "deepseek-ai/deepseek-harness";
pub const OFFICIAL_INSTALLER_URL: &str = "https://download.deepseek.com/desktop/dsh-latest-windows-x64.exe";

fn default_channel() -> String { "stable".into() }
fn default_feed() -> String { "https://api.github.com/repos/deepseek-ai/deepseek-harness/releases".into() }
fn default_installer_url() -> String { OFFICIAL_INSTALLER_URL.into() }
fn default_schema() -> u32 { 2 }

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Config {
    pub schema_version: u32,
    pub data_root: String,
    /// GitHub releases API used to enumerate official DSH versions.
    pub download_feed: String,
    /// Official Windows NSIS installer URL (latest build).
    pub installer_url: String,
    pub channel: String,
    pub launch_args: Vec<String>,
    pub stop_timeout_seconds: u64,
}

impl Default for Config {
    fn default() -> Self {
        let data_root = dirs::data_local_dir()
            .unwrap_or_else(|| std::path::PathBuf::from("."))
            .join("QianmianDsh")
            .to_string_lossy()
            .to_string();
        Self {
            schema_version: default_schema(),
            data_root,
            download_feed: default_feed(),
            installer_url: default_installer_url(),
            channel: default_channel(),
            launch_args: Vec::new(),
            stop_timeout_seconds: 8,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct HistoryEntry {
    pub action: String,
    pub version: String,
    pub at: String,
    pub note: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Instance {
    pub schema_version: u32,
    pub id: String,
    pub name: String,
    pub folder: String,
    pub version: String,
    /// "download" | "official-local" | "restore"
    pub source: String,
    /// Absolute path to the official "DeepSeek Harness.exe".
    pub runtime_exe: String,
    /// Dedicated workspace inside the instance (or user-chosen folder).
    pub workspace: String,
    pub created_at: String,
    pub last_started_at: Option<String>,
    pub last_stopped_at: Option<String>,
    pub last_error: Option<String>,
    pub pid: Option<u32>,
    pub history: Vec<HistoryEntry>,
    /// Derived fields, refreshed by list/get commands.
    pub status: String,
    /// Instance folder: <data_root>/instances/<id>
    pub store_path: String,
    /// Official DSH_HOME for this instance: <store_path>/config
    pub config_path: String,
    /// Official plugin profile: <store_path>/config/profiles/desktop
    pub plugins_path: String,
    /// Dedicated Electron user-data dir: <store_path>/electron
    pub data_path: String,
    pub logs_path: String,
}

impl Default for Instance {
    fn default() -> Self {
        Self {
            schema_version: 2,
            id: String::new(),
            name: String::new(),
            folder: String::new(),
            version: String::new(),
            source: String::new(),
            runtime_exe: String::new(),
            workspace: String::new(),
            created_at: String::new(),
            last_started_at: None,
            last_stopped_at: None,
            last_error: None,
            pid: None,
            history: Vec::new(),
            status: "notRunning".into(),
            store_path: String::new(),
            config_path: String::new(),
            plugins_path: String::new(),
            data_path: String::new(),
            logs_path: String::new(),
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct Dashboard {
    pub app_version: String,
    pub config: Config,
    pub instances: Vec<Instance>,
    pub running_count: usize,
    pub config_file: String,
}

#[derive(Clone, Debug, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct ReleaseInfo {
    pub version: String,
    pub tag: String,
    pub url: String,
    pub size: u64,
    pub sha256: String,
    pub release_date: String,
    pub channel: String,
    pub file_name: String,
    pub downloaded: bool,
    pub downloaded_path: String,
    /// Installed official program root under <data_root>/downloads/<version>.
    pub installed_path: String,
    pub prerelease: bool,
    /// True when the official CDN currently serves this exact version.
    pub latest: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct DownloadTask {
    pub id: String,
    #[serde(default)]
    pub created_at: String,
    pub version: String,
    pub url: String,
    pub file_name: String,
    pub saved_path: String,
    pub status: String,
    pub downloaded: u64,
    pub total: u64,
    pub speed: u64,
    pub error: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct BackupMeta {
    pub id: String,
    pub instance_id: String,
    pub instance_name: String,
    pub instance_folder: String,
    pub version: String,
    pub kind: String,
    pub created_at: String,
    pub size_bytes: u64,
    pub app_version: String,
    pub note: String,
}

#[derive(Clone, Debug, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct ActionResult {
    pub message: String,
    pub instance: Option<Instance>,
    pub backup: Option<BackupMeta>,
}
