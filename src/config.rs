//! Persistent chat configuration loaded through the SDK `ConfigStore`.

use serde::{Deserialize, Serialize};
use sunrise_plugin_sdk::config::ConfigStore;
use sunrise_plugin_sdk::error::{SdkError, SdkResult};

pub const CONFIG_PATH: &str = "chat.toml";
pub const MAX_SLOWMODE_SECONDS: u64 = 3600;
pub const MAX_MESSAGE_LENGTH: usize = 256;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ChatConfig {
    pub local_radius_blocks: f64,
    pub cooldown_ms: u64,
    pub duplicate_window_ms: u64,
    pub slowmode_seconds: u64,
    pub max_message_length: usize,
    pub muted: bool,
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
        self
    }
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
        };
        save_config(&store, &config)?;
        assert!(store.exists(CONFIG_PATH));
        let loaded = load_config(&store)?;
        assert_eq!(loaded, config.normalized());
        Ok(())
    }
}
