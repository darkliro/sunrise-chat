//! Persistent chat configuration loaded through the SDK `ConfigStore`.

use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::{Component, Path, PathBuf};

use serde::{Deserialize, Serialize};
use sunrise_plugin_sdk::config::ConfigStore;
use sunrise_plugin_sdk::error::{SdkError, SdkResult};

pub const CONFIG_PATH: &str = "chat.toml";
pub const STATE_PATH: &str = "state.toml";
pub const MAX_SLOWMODE_SECONDS: u64 = 3600;
pub const MAX_MESSAGE_LENGTH: usize = 256;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ChatConfig {
    pub local_radius_blocks: f64,
    pub cooldown_ms: u64,
    pub duplicate_window_ms: u64,
    pub slowmode_seconds: u64,
    pub max_message_length: usize,
    pub muted: bool,
    /// Per-key chat templates: `global`, `local`, `staff`, `msg`, `spy`.
    ///
    /// Templates understand `%player%`, `%sender%`, `%target%`, `%message%`,
    /// `%channel%`, `%prefix%`, `%suffix%` and external PAPI placeholders.
    pub formats: BTreeMap<String, String>,
    /// Optional aliases for `formats.<channel>`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub global_format: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub local_format: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub staff_format: Option<String>,
}

impl Default for ChatConfig {
    fn default() -> Self {
        Self {
            local_radius_blocks: 128.0,
            cooldown_ms: 1_000,
            duplicate_window_ms: 5_000,
            slowmode_seconds: 0,
            max_message_length: MAX_MESSAGE_LENGTH,
            muted: false,
            formats: BTreeMap::new(),
            global_format: None,
            local_format: None,
            staff_format: None,
        }
    }
}

impl ChatConfig {
    /// Clamps radius, slowmode and message length to sane bounds.
    #[must_use]
    pub fn normalized(mut self) -> Self {
        if !self.local_radius_blocks.is_finite() || self.local_radius_blocks < 0.0 {
            self.local_radius_blocks = 128.0;
        }
        self.local_radius_blocks = self.local_radius_blocks.min(4_096.0);
        self.slowmode_seconds = self.slowmode_seconds.min(MAX_SLOWMODE_SECONDS);
        if self.max_message_length == 0 {
            self.max_message_length = MAX_MESSAGE_LENGTH;
        }
        self.max_message_length = self.max_message_length.min(1_024);
        let mut formats = BTreeMap::new();
        for (key, value) in std::mem::take(&mut self.formats) {
            let key = key.trim().to_ascii_lowercase();
            let value = value.trim().to_owned();
            if !key.is_empty() && !value.is_empty() {
                formats.insert(key, value);
            }
        }
        for (key, alias) in [
            ("global", self.global_format.take()),
            ("local", self.local_format.take()),
            ("staff", self.staff_format.take()),
        ] {
            if let Some(value) = alias {
                let value = value.trim().to_owned();
                if !value.is_empty() && !formats.contains_key(key) {
                    formats.insert(key.to_owned(), value);
                }
            }
        }
        self.formats = formats;
        self
    }

    /// Returns a configured template for `key`, if one is present.
    #[must_use]
    pub fn format_for(&self, key: &str) -> Option<&str> {
        self.formats
            .get(&key.to_ascii_lowercase())
            .map(String::as_str)
            .filter(|value| !value.trim().is_empty())
    }
}

/// Persistent runtime state (player mutes, ignore relations and social spy viewers).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct RuntimeState {
    pub muted_players: Vec<String>,
    pub ignores: BTreeMap<String, Vec<String>>,
    pub spies: Vec<String>,
}

/// Loads `state.toml` from the plugin-scoped store, returning defaults when absent.
pub fn load_state(store: &dyn ConfigStore) -> SdkResult<RuntimeState> {
    match store.load_raw(STATE_PATH)? {
        Some(raw) => toml::from_str(&raw)
            .map_err(|err| SdkError::ConfigError(format!("invalid {STATE_PATH}: {err}"))),
        None => Ok(RuntimeState::default()),
    }
}

/// Serializes and stores runtime state through `ConfigStore`.
pub fn save_state(store: &dyn ConfigStore, state: &RuntimeState) -> SdkResult<()> {
    let raw = toml::to_string(state)
        .map_err(|err| SdkError::ConfigError(format!("failed to render {STATE_PATH}: {err}")))?;
    store.save_raw(STATE_PATH, &raw)
}

fn confined_state_path(path: &Path) -> SdkResult<PathBuf> {
    if path.as_os_str().is_empty() {
        return Err(SdkError::ConfigError(
            "chat state path must not be empty".to_owned(),
        ));
    }
    for component in path.components() {
        if matches!(component, Component::ParentDir) {
            return Err(SdkError::ConfigError(format!(
                "chat state path {} contains a parent traversal",
                path.display()
            )));
        }
    }
    let parent = path
        .parent()
        .ok_or_else(|| SdkError::ConfigError("chat state path has no parent".to_owned()))?;
    match fs::symlink_metadata(parent) {
        Ok(meta) if meta.file_type().is_symlink() => {
            return Err(SdkError::ConfigError(format!(
                "refusing symlinked chat data directory {}",
                parent.display()
            )));
        }
        Ok(meta) if !meta.is_dir() => {
            return Err(SdkError::ConfigError(format!(
                "chat data path {} is not a directory",
                parent.display()
            )));
        }
        Ok(_) => {}
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            fs::create_dir_all(parent).map_err(|err| {
                SdkError::ConfigError(format!(
                    "failed to create chat data directory {}: {err}",
                    parent.display()
                ))
            })?;
        }
        Err(err) => {
            return Err(SdkError::ConfigError(format!(
                "failed to inspect chat data directory {}: {err}",
                parent.display()
            )));
        }
    }
    let canonical_parent = fs::canonicalize(parent).map_err(|err| {
        SdkError::ConfigError(format!(
            "failed to canonicalize chat data directory {}: {err}",
            parent.display()
        ))
    })?;
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_symlink() => {
            return Err(SdkError::ConfigError(format!(
                "refusing symlinked chat state file {}",
                path.display()
            )));
        }
        Ok(meta) if meta.is_dir() => {
            return Err(SdkError::ConfigError(format!(
                "refusing directory as chat state file {}",
                path.display()
            )));
        }
        Ok(_) => {}
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
        Err(err) => {
            return Err(SdkError::ConfigError(format!(
                "failed to inspect chat state file {}: {err}",
                path.display()
            )));
        }
    }
    Ok(canonical_parent.join(STATE_PATH))
}

/// Loads runtime state from an absolute plugin data path (`<dir>/state.toml`).
pub fn load_state_file(dir: &Path) -> SdkResult<Option<RuntimeState>> {
    let path = confined_state_path(&dir.join(STATE_PATH))?;
    match fs::read_to_string(&path) {
        Ok(raw) => toml::from_str::<RuntimeState>(&raw)
            .map(Some)
            .map_err(|err| SdkError::ConfigError(format!("invalid {STATE_PATH}: {err}"))),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(SdkError::ConfigError(format!(
            "failed to read {}: {err}",
            path.display()
        ))),
    }
}

/// Atomically writes runtime state (`temp + fsync + rename`, mode `0600`).
pub fn save_state_file(dir: &Path, state: &RuntimeState) -> SdkResult<()> {
    let target = confined_state_path(&dir.join(STATE_PATH))?;
    let parent = target
        .parent()
        .ok_or_else(|| SdkError::ConfigError("chat state path has no parent".to_owned()))?;
    let raw = toml::to_string(state)
        .map_err(|err| SdkError::ConfigError(format!("failed to render {STATE_PATH}: {err}")))?;
    let counter = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_nanos() as u64)
        .unwrap_or(0);
    let temp = parent.join(format!(
        ".{STATE_PATH}.tmp-{}-{counter}",
        std::process::id()
    ));
    let result = (|| -> SdkResult<()> {
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options.open(&temp).map_err(|err| {
            SdkError::ConfigError(format!("failed to create {}: {err}", temp.display()))
        })?;
        file.write_all(raw.as_bytes()).map_err(|err| {
            SdkError::ConfigError(format!("failed to write {}: {err}", temp.display()))
        })?;
        file.sync_all().map_err(|err| {
            SdkError::ConfigError(format!("failed to sync {}: {err}", temp.display()))
        })?;
        drop(file);
        fs::rename(&temp, &target).map_err(|err| {
            SdkError::ConfigError(format!("failed to replace {}: {err}", target.display()))
        })?;
        if let Ok(directory) = File::open(parent) {
            let _ = directory.sync_all();
        }
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temp);
    }
    result
}

/// Loads `chat.toml` from the plugin-scoped store, returning defaults when absent.
pub fn load_config(store: &dyn ConfigStore) -> SdkResult<ChatConfig> {
    match store.load_raw(CONFIG_PATH)? {
        Some(raw) => toml::from_str::<ChatConfig>(&raw)
            .map(ChatConfig::normalized)
            .map_err(|err| SdkError::ConfigError(format!("invalid {CONFIG_PATH}: {err}"))),
        None => Ok(ChatConfig::default().normalized()),
    }
}

/// Serializes and stores the configuration atomically through `ConfigStore`.
pub fn save_config(store: &dyn ConfigStore, config: &ChatConfig) -> SdkResult<()> {
    let normalized = config.clone().normalized();
    let raw = toml::to_string(&normalized)
        .map_err(|err| SdkError::ConfigError(format!("failed to render {CONFIG_PATH}: {err}")))?;
    store.save_raw(CONFIG_PATH, &raw)
}

#[cfg(test)]
mod tests {
    use super::*;
    use sunrise_plugin_sdk::config::MemoryConfigStore;

    #[test]
    fn defaults_are_normalized() {
        let config = ChatConfig::default().normalized();
        assert_eq!(config.local_radius_blocks, 128.0);
        assert_eq!(config.cooldown_ms, 1_000);
        assert_eq!(config.duplicate_window_ms, 5_000);
        assert_eq!(config.slowmode_seconds, 0);
        assert_eq!(config.max_message_length, MAX_MESSAGE_LENGTH);
        assert!(!config.muted);
    }

    #[test]
    fn normalize_clamps_fields() {
        let config = ChatConfig {
            local_radius_blocks: -5.0,
            slowmode_seconds: 99_999,
            max_message_length: 0,
            ..ChatConfig::default()
        }
        .normalized();
        assert_eq!(config.local_radius_blocks, 128.0);
        assert_eq!(config.slowmode_seconds, MAX_SLOWMODE_SECONDS);
        assert_eq!(config.max_message_length, MAX_MESSAGE_LENGTH);

        let huge = ChatConfig {
            local_radius_blocks: 99_999.0,
            max_message_length: 99_999,
            ..ChatConfig::default()
        }
        .normalized();
        assert_eq!(huge.local_radius_blocks, 4_096.0);
        assert_eq!(huge.max_message_length, 1_024);
    }

    #[test]
    fn config_roundtrips_through_store() -> SdkResult<()> {
        let store = MemoryConfigStore::new();
        assert!(!store.exists(CONFIG_PATH));
        let config = ChatConfig {
            local_radius_blocks: 64.0,
            cooldown_ms: 250,
            duplicate_window_ms: 2_000,
            slowmode_seconds: 5,
            max_message_length: 120,
            muted: true,
            ..ChatConfig::default()
        };
        save_config(&store, &config)?;
        assert!(store.exists(CONFIG_PATH));
        let loaded = load_config(&store)?;
        assert_eq!(loaded, config.normalized());
        Ok(())
    }
}
