#![forbid(unsafe_code)]
//! `sunrise-chat`: channel-based SMP chat with rich formatting, mentions and moderation hooks.

pub mod config;
pub mod engine;
pub mod sdk_plugin;

use std::sync::Arc;

use sunrise_plugin_sdk::admin_panel::PanelDescriptor;
use sunrise_plugin_sdk::plugin::PluginMeta;
use sunrise_plugin_sdk::prelude::{Plugin, PluginContext, SdkResult};

pub struct SunriseChatPlugin {
    meta: PluginMeta,
    service: Arc<ChatService>,
}

pub use config::{
    CONFIG_PATH, ChatConfig, MAX_MESSAGE_LENGTH, MAX_SLOWMODE_SECONDS, RuntimeState, STATE_PATH,
    load_config, load_state, load_state_file, save_config, save_state, save_state_file,
};
pub use engine::{
    Channel, RejectReason, build_delivery, format_chat_message, format_direct_message,
    format_with_template, highlight_mentions,
};
pub use sdk_plugin::{
    ADMIN_PERMISSION, CHAT_PREFIX, COMMAND_ADMIN, COMMAND_CHANNEL, COMMAND_GLOBAL, COMMAND_IGNORE,
    COMMAND_LOCAL, COMMAND_MESSAGE, COMMAND_REPLY, COMMAND_SPY, COMMAND_STAFF, ChatOutcome,
    ChatService, ChatStatus, PLUGIN_NAME, SPY_PERMISSION, STAFF_PERMISSION, deliver_chat,
    deliver_to_host, plugin_meta, process_chat_message, record_audit, register_commands,
    system_clock_millis,
};

impl SunriseChatPlugin {
    #[must_use]
    pub fn new() -> Self {
        Self {
            meta: plugin_meta(),
            service: Arc::new(ChatService::new(ChatConfig::default())),
        }
    }

    #[must_use]
    pub fn with_service(service: Arc<ChatService>) -> Self {
        Self {
            meta: plugin_meta(),
            service,
        }
    }

    #[must_use]
    pub fn service(&self) -> Arc<ChatService> {
        Arc::clone(&self.service)
    }

    #[must_use]
    pub fn panel_descriptor(&self) -> PanelDescriptor {
        self.service.panel_descriptor()
    }
}

impl Default for SunriseChatPlugin {
    fn default() -> Self {
        Self::new()
    }
}

impl Plugin for SunriseChatPlugin {
    fn meta(&self) -> &PluginMeta {
        &self.meta
    }

    fn on_enable(&mut self, ctx: &mut PluginContext<'_>) -> SdkResult<()> {
        sdk_plugin::enable_plugin(self, ctx)
    }

    fn on_disable(&mut self, ctx: &mut PluginContext<'_>) -> SdkResult<()> {
        sdk_plugin::disable_plugin(self, ctx)
    }
}
