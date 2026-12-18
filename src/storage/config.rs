//! TOML configuration. Tokens are never stored here — only `credential_ref`.
//!
//! Draft settings live in the settings window; the active configuration is
//! only replaced atomically after a successful connection check.

use std::collections::BTreeMap;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use uuid::Uuid;

pub const CONFIG_VERSION: u32 = 1;

/// Search scope: all accessible projects, or a selected subset.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct SearchScope {
    #[serde(default = "default_true")]
    pub all: bool,
    #[serde(default)]
    pub project_ids: Vec<i64>,
}

impl Default for SearchScope {
    fn default() -> Self {
        Self {
            all: true,
            project_ids: Vec::new(),
        }
    }
}

impl SearchScope {
    pub fn allows(&self, project_id: i64) -> bool {
        self.all || self.project_ids.contains(&project_id)
    }

    pub fn summary(&self, projects: &[(i64, String)]) -> String {
        if self.all {
            "全部可访问项目".to_string()
        } else if self.project_ids.is_empty() {
            "未选择项目（不会显示候选任务）".to_string()
        } else {
            let names: Vec<String> = self
                .project_ids
                .iter()
                .filter_map(|id| {
                    projects
                        .iter()
                        .find(|(pid, _)| pid == id)
                        .map(|(_, title)| title.clone())
                        .or_else(|| Some(format!("#{id}")))
                })
                .collect();
            format!("已选 {} 个项目：{}", self.project_ids.len(), names.join("、"))
        }
    }
}

fn default_true() -> bool {
    true
}

/// Stored preferences for one Vikunja instance (site + local config UUID).
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct InstanceConfig {
    pub instance_id: String,
    pub api_url: String,
    pub credential_ref: String,
    #[serde(default)]
    pub owner_id: String,
    #[serde(default)]
    pub scope: SearchScope,
    #[serde(default)]
    pub allow_loopback_http: bool,
    #[serde(default)]
    pub last_selected: Option<i64>,
    #[serde(default)]
    pub recent: Vec<i64>,
    /// Stable account key (e.g. `id:username`) captured at connection test
    /// time. Used to confirm account identity when repairing a token.
    #[serde(default)]
    pub account_key: Option<String>,
}

/// Layout of the resident bar. The mode is independent of the timer state.
#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
pub enum WidgetMode {
    #[default]
    Mini,
    Compact,
}

impl WidgetMode {
    pub fn as_str(self) -> &'static str {
        match self {
            WidgetMode::Mini => "mini",
            WidgetMode::Compact => "compact",
        }
    }

    pub fn parse(value: &str) -> Self {
        match value {
            "compact" => WidgetMode::Compact,
            _ => WidgetMode::Mini,
        }
    }
}

/// Idle detection preferences ("计时 → 空闲检测").
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct IdlePrefs {
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default = "default_idle_threshold")]
    pub threshold_minutes: u32,
    #[serde(default = "default_true")]
    pub pause_on_lock: bool,
    #[serde(default = "default_true")]
    pub pause_on_sleep: bool,
}

impl Default for IdlePrefs {
    fn default() -> Self {
        Self {
            enabled: true,
            threshold_minutes: 5,
            pause_on_lock: true,
            pause_on_sleep: true,
        }
    }
}

impl IdlePrefs {
    pub const THRESHOLD_OPTIONS: [u32; 6] = [1, 3, 5, 10, 15, 30];

    pub fn threshold_ms(&self) -> u64 {
        u64::from(self.threshold_minutes.max(1)) * 60_000
    }
}

fn default_idle_threshold() -> u32 {
    5
}

/// Color theme preference. `System` follows the Windows app theme.
#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ThemeMode {
    #[default]
    System,
    Light,
    Dark,
}

impl ThemeMode {
    pub fn as_str(self) -> &'static str {
        match self {
            ThemeMode::System => "system",
            ThemeMode::Light => "light",
            ThemeMode::Dark => "dark",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            ThemeMode::System => "跟随系统",
            ThemeMode::Light => "浅色",
            ThemeMode::Dark => "深色",
        }
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct AppearancePrefs {
    #[serde(default)]
    pub theme: ThemeMode,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct WindowPrefs {
    #[serde(default)]
    pub mode: WidgetMode,
    #[serde(default = "default_true")]
    pub always_on_top: bool,
    #[serde(default = "default_true")]
    pub remember_position: bool,
    #[serde(default)]
    pub x: Option<f32>,
    #[serde(default)]
    pub y: Option<f32>,
    #[serde(default)]
    pub width: Option<f32>,
    #[serde(default)]
    pub height: Option<f32>,
}

impl Default for WindowPrefs {
    fn default() -> Self {
        Self {
            mode: WidgetMode::Mini,
            always_on_top: true,
            remember_position: true,
            x: None,
            y: None,
            width: None,
            height: None,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AppConfig {
    pub version: u32,
    pub local_uuid: String,
    #[serde(default)]
    pub active_instance: Option<String>,
    #[serde(default)]
    pub instances: BTreeMap<String, InstanceConfig>,
    #[serde(default)]
    pub window: WindowPrefs,
    #[serde(default)]
    pub idle: IdlePrefs,
    #[serde(default)]
    pub appearance: AppearancePrefs,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            version: CONFIG_VERSION,
            local_uuid: Uuid::new_v4().to_string(),
            active_instance: None,
            instances: BTreeMap::new(),
            window: WindowPrefs::default(),
            idle: IdlePrefs::default(),
            appearance: AppearancePrefs::default(),
        }
    }
}

impl AppConfig {
    /// Ensure generated identifiers exist even if the TOML was hand-edited.
    pub fn ensure_defaults(&mut self) {
        if self.local_uuid.trim().is_empty() {
            self.local_uuid = Uuid::new_v4().to_string();
        }
        if self.version == 0 {
            self.version = CONFIG_VERSION;
        }
        if self.idle.threshold_minutes == 0 {
            self.idle.threshold_minutes = 5;
        }
        for instance in self.instances.values_mut() {
            if instance.owner_id.trim().is_empty() {
                instance.owner_id = format!("fw-{}", &Uuid::new_v4().simple().to_string()[..12]);
            }
            if instance.credential_ref.trim().is_empty() {
                instance.credential_ref = credential_ref(&self.local_uuid, &instance.instance_id);
            }
        }
    }

    pub fn active_instance(&self) -> Option<&InstanceConfig> {
        self.active_instance
            .as_ref()
            .and_then(|id| self.instances.get(id))
    }

    pub fn active_instance_mut(&mut self) -> Option<&mut InstanceConfig> {
        let id = self.active_instance.clone()?;
        self.instances.get_mut(&id)
    }

    pub fn find_instance_by_url(&self, api_url: &str) -> Option<&InstanceConfig> {
        self.instances.values().find(|i| i.api_url == api_url)
    }

    /// Build a new instance record with a fresh credential reference.
    pub fn new_instance(&mut self, api_url: &str, allow_loopback_http: bool) -> InstanceConfig {
        let instance_id = Uuid::new_v4().to_string();
        let instance = InstanceConfig {
            credential_ref: credential_ref(&self.local_uuid, &instance_id),
            instance_id,
            api_url: api_url.to_string(),
            owner_id: format!("fw-{}", &Uuid::new_v4().simple().to_string()[..12]),
            scope: SearchScope::default(),
            allow_loopback_http,
            last_selected: None,
            recent: Vec::new(),
            account_key: None,
        };
        self.instances
            .insert(instance.instance_id.clone(), instance.clone());
        instance
    }

    pub fn record_recent(&mut self, instance_id: &str, task_id: i64, max: usize) {
        if let Some(instance) = self.instances.get_mut(instance_id) {
            instance.recent.retain(|id| *id != task_id);
            instance.recent.insert(0, task_id);
            instance.recent.truncate(max);
        }
    }

    pub fn save_atomic(&self, path: &Path) -> Result<(), ConfigError> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let text = toml::to_string_pretty(self).map_err(|e| ConfigError::Serialize(e.to_string()))?;
        let file_name = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("config.toml");
        let tmp = path.with_file_name(format!("{file_name}.tmp-{}", Uuid::new_v4().simple()));
        {
            let mut file = fs::File::create(&tmp)?;
            file.write_all(text.as_bytes())?;
            file.sync_all()?;
        }
        // std::fs::rename uses MoveFileExW(MOVEFILE_REPLACE_EXISTING) on Windows.
        if let Err(err) = fs::rename(&tmp, path) {
            let _ = fs::remove_file(&tmp);
            return Err(ConfigError::Io(err));
        }
        Ok(())
    }

    pub fn load(path: &Path) -> Result<Self, ConfigError> {
        match fs::read_to_string(path) {
            Ok(text) => {
                let mut config: AppConfig =
                    toml::from_str(&text).map_err(|e| ConfigError::Parse(e.to_string()))?;
                config.ensure_defaults();
                Ok(config)
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(err) => Err(ConfigError::Io(err)),
        }
    }

    pub fn load_lenient(path: &Path) -> (Self, Option<String>) {
        match Self::load(path) {
            Ok(config) => (config, None),
            Err(err) => {
                // Keep the unreadable file for inspection, never delete it.
                let backup = path.with_extension(format!("toml.bad-{}", Uuid::new_v4().simple()));
                let _ = fs::copy(path, &backup);
                (Self::default(), Some(err.to_string()))
            }
        }
    }
}

pub fn credential_ref(local_uuid: &str, instance_id: &str) -> String {
    format!("focus-widget:{local_uuid}:{instance_id}")
}

pub fn default_config_dir() -> PathBuf {
    if let Ok(appdata) = std::env::var("APPDATA") {
        if !appdata.trim().is_empty() {
            return PathBuf::from(appdata).join("FocusWidget");
        }
    }
    home_dir().join(".config").join("focus-widget")
}

pub fn default_config_path() -> PathBuf {
    default_config_dir().join("config.toml")
}

pub fn default_data_dir() -> PathBuf {
    if let Ok(local) = std::env::var("LOCALAPPDATA") {
        if !local.trim().is_empty() {
            return PathBuf::from(local).join("FocusWidget");
        }
    }
    home_dir().join(".local").join("share").join("focus-widget")
}

fn home_dir() -> PathBuf {
    std::env::var("USERPROFILE")
        .or_else(|_| std::env::var("HOME"))
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from("."))
}

#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    #[error("配置读写失败：{0}")]
    Io(#[from] std::io::Error),
    #[error("配置格式错误：{0}")]
    Parse(String),
    #[error("配置序列化失败：{0}")]
    Serialize(String),
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir() -> PathBuf {
        let dir = std::env::temp_dir().join(format!("focus-widget-cfg-{}", Uuid::new_v4().simple()));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn defaults_are_as_designed() {
        let cfg = AppConfig::default();
        assert_eq!(cfg.version, 1);
        assert!(!cfg.local_uuid.is_empty());
        assert!(cfg.window.always_on_top);
        assert!(cfg.window.remember_position);
        assert_eq!(cfg.window.mode, WidgetMode::Mini);
        assert!(cfg.idle.enabled);
        assert_eq!(cfg.idle.threshold_minutes, 5);
        assert!(cfg.idle.pause_on_lock);
        assert!(cfg.idle.pause_on_sleep);
        assert!(SearchScope::default().all);
        assert!(cfg.active_instance.is_none());
    }

    #[test]
    fn old_config_without_mode_or_idle_uses_defaults() {
        let dir = temp_dir();
        let path = dir.join("config.toml");
        fs::write(
            &path,
            "version = 1\nlocal_uuid = \"local-x\"\n\n[window]\nalways_on_top = false\n",
        )
        .unwrap();
        let cfg = AppConfig::load(&path).unwrap();
        assert_eq!(cfg.window.mode, WidgetMode::Mini);
        assert!(!cfg.window.always_on_top);
        assert!(cfg.idle.enabled);
        assert_eq!(cfg.idle.threshold_minutes, 5);
        assert_eq!(cfg.appearance.theme, ThemeMode::System);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn appearance_theme_round_trip() {
        let dir = temp_dir();
        let path = dir.join("config.toml");
        let mut cfg = AppConfig::default();
        cfg.appearance.theme = ThemeMode::Light;
        cfg.save_atomic(&path).unwrap();
        let loaded = AppConfig::load(&path).unwrap();
        assert_eq!(loaded.appearance.theme, ThemeMode::Light);
        cfg.appearance.theme = ThemeMode::Dark;
        cfg.save_atomic(&path).unwrap();
        assert_eq!(
            AppConfig::load(&path).unwrap().appearance.theme,
            ThemeMode::Dark
        );
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn mode_and_idle_round_trip() {
        let dir = temp_dir();
        let path = dir.join("config.toml");
        let mut cfg = AppConfig::default();
        cfg.window.mode = WidgetMode::Compact;
        cfg.idle = IdlePrefs {
            enabled: false,
            threshold_minutes: 15,
            pause_on_lock: false,
            pause_on_sleep: true,
        };
        cfg.save_atomic(&path).unwrap();
        let loaded = AppConfig::load(&path).unwrap();
        assert_eq!(loaded.window.mode, WidgetMode::Compact);
        assert_eq!(loaded.idle.threshold_minutes, 15);
        assert!(!loaded.idle.enabled);
        assert!(!loaded.idle.pause_on_lock);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn snapshot_round_trip_and_no_token_field() {
        let dir = temp_dir();
        let path = dir.join("config.toml");
        let mut cfg = AppConfig::default();
        let inst = cfg.new_instance("https://tasks.example.org/api/v2", false);
        cfg.active_instance = Some(inst.instance_id.clone());
        cfg.record_recent(&inst.instance_id, 5, 10);
        cfg.record_recent(&inst.instance_id, 6, 10);
        cfg.record_recent(&inst.instance_id, 5, 10);
        cfg.window.x = Some(120.0);
        cfg.save_atomic(&path).unwrap();
        let text = fs::read_to_string(&path).unwrap();
        assert!(text.contains("credential_ref"));
        assert!(!text.to_lowercase().contains("token"));
        let loaded = AppConfig::load(&path).unwrap();
        assert_eq!(loaded.active_instance, cfg.active_instance);
        assert_eq!(loaded.active_instance().unwrap().recent, vec![5, 6]);
        assert_eq!(loaded.window.x, Some(120.0));
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn missing_file_is_default_and_corrupt_file_is_preserved() {
        let dir = temp_dir();
        let path = dir.join("config.toml");
        assert!(AppConfig::load(&path).unwrap().instances.is_empty());
        fs::write(&path, "not = [valid toml").unwrap();
        let (cfg, warning) = AppConfig::load_lenient(&path);
        assert!(warning.is_some());
        assert!(cfg.instances.is_empty());
        let backups = fs::read_dir(&dir).unwrap().count();
        assert!(backups >= 2, "bad config should be backed up");
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn credential_refs_are_isolated_per_local_uuid_and_instance() {
        let a = credential_ref("local-a", "inst-1");
        let b = credential_ref("local-b", "inst-1");
        let c = credential_ref("local-a", "inst-2");
        assert_ne!(a, b);
        assert_ne!(a, c);
        assert!(a.starts_with("focus-widget:"));
    }
}
