//! Sunrise SDK binding: channels, delivery, moderation, commands and admin panel.

use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, RwLock};
use std::time::{SystemTime, UNIX_EPOCH};

use sunrise_plugin_sdk::admin_panel::{PanelDescriptor, PanelWidget};
use sunrise_plugin_sdk::brigadier::ArgumentType;
use sunrise_plugin_sdk::chat::{ChatChannel, ChatDelivery, ChatDeliveryHost};
use sunrise_plugin_sdk::command::{ArgSpec, CommandContext, CommandSpec};
use sunrise_plugin_sdk::component::Component;
use sunrise_plugin_sdk::config::{ConfigStore, ScopedConfigStore};
use sunrise_plugin_sdk::error::SdkResult;
use sunrise_plugin_sdk::event::{Cancellable, EventPriority};
use sunrise_plugin_sdk::events::player::AsyncChatEvent;
use sunrise_plugin_sdk::identity::{PlayerId, PlayerRef};
use sunrise_plugin_sdk::ops::{AuditRecord, AuditSink};
use sunrise_plugin_sdk::plugin::{ApiVersion, CommandResult, PluginMeta};
use sunrise_plugin_sdk::prelude::{PluginContext, ServerContext};
use sunrise_plugin_sdk::spatial::Location;
use sunrise_plugin_sdk::world_services::PlaceholderResolver;

use crate::SunriseChatPlugin;
use crate::config::{
    ChatConfig, MAX_SLOWMODE_SECONDS, RuntimeState, load_config, load_state, load_state_file,
    save_config, save_state, save_state_file,
};
use crate::engine::{
    Channel, RejectReason, format_chat_message, format_direct_message, format_with_template,
};

pub const PLUGIN_NAME: &str = "sunrise-chat";
pub const COMMAND_CHANNEL: &str = "ch";
pub const COMMAND_GLOBAL: &str = "g";
pub const COMMAND_LOCAL: &str = "l";
pub const COMMAND_STAFF: &str = "sc";
pub const COMMAND_IGNORE: &str = "ignore";
pub const COMMAND_MESSAGE: &str = "msg";
pub const COMMAND_REPLY: &str = "reply";
pub const COMMAND_SPY: &str = "spy";
pub const COMMAND_ADMIN: &str = "chat";
pub const STAFF_PERMISSION: &str = "sunrise.chat.staff";
pub const ADMIN_PERMISSION: &str = "sunrise.chat.admin";
pub const SPY_PERMISSION: &str = "sunrise.chat.spy";
pub const CHAT_PREFIX: &str = "[Chat]";
const MAX_RECENT_ACTIONS: usize = 20;

#[must_use]
pub fn plugin_meta() -> PluginMeta {
    PluginMeta::new(PLUGIN_NAME, env!("CARGO_PKG_VERSION")).with_api_version(ApiVersion::new(8, 0))
}

/// Wall-clock milliseconds used by the default service clock.
#[must_use]
pub fn system_clock_millis() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| u64::try_from(duration.as_millis()).unwrap_or(u64::MAX))
        .unwrap_or(0)
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct LastMessage {
    normalized: String,
    at_ms: u64,
}

struct ServiceState {
    config: ChatConfig,
    active_channels: HashMap<PlayerId, Channel>,
    ignores: HashMap<PlayerId, BTreeSet<PlayerId>>,
    last_partners: HashMap<PlayerId, PlayerId>,
    spies: BTreeSet<PlayerId>,
    last_sent: HashMap<PlayerId, u64>,
    last_messages: HashMap<PlayerId, LastMessage>,
    player_muted: BTreeSet<PlayerId>,
    channel_counts: BTreeMap<Channel, u64>,
    total_messages: u64,
    rejected_total: u64,
    recent_actions: VecDeque<String>,
    revision: u64,
}

/// Snapshot of chat runtime state used by status output and tests.
#[derive(Clone, Debug, PartialEq)]
pub struct ChatStatus {
    pub config: ChatConfig,
    pub channel_counts: BTreeMap<Channel, u64>,
    pub total_messages: u64,
    pub rejected_total: u64,
    pub muted: bool,
    pub slowmode_seconds: u64,
    pub recent_actions: Vec<String>,
}

/// Outcome of routing one player chat message.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ChatOutcome {
    Delivered {
        channel: Channel,
        recipients: usize,
        delivered: usize,
        message: String,
    },
    Rejected(RejectReason),
}

/// Thread-safe chat service exported through `ServiceRegistry`.
pub struct ChatService {
    inner: Mutex<ServiceState>,
    clock: Arc<dyn Fn() -> u64 + Send + Sync>,
    storage_dir: RwLock<Option<PathBuf>>,
}

impl ChatService {
    #[must_use]
    pub fn new(config: ChatConfig) -> Self {
        Self::with_clock(config, Arc::new(system_clock_millis))
    }

    #[must_use]
    pub fn with_clock(config: ChatConfig, clock: Arc<dyn Fn() -> u64 + Send + Sync>) -> Self {
        Self {
            inner: Mutex::new(ServiceState {
                config: config.normalized(),
                active_channels: HashMap::new(),
                ignores: HashMap::new(),
                last_partners: HashMap::new(),
                spies: BTreeSet::new(),
                last_sent: HashMap::new(),
                last_messages: HashMap::new(),
                player_muted: BTreeSet::new(),
                channel_counts: BTreeMap::new(),
                total_messages: 0,
                rejected_total: 0,
                recent_actions: VecDeque::new(),
                revision: 0,
            }),
            clock,
            storage_dir: RwLock::new(None),
        }
    }

    fn lock_state(&self) -> MutexGuard<'_, ServiceState> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Binds direct atomic state-file persistence to an absolute plugin data directory.
    pub fn bind_storage_dir(&self, dir: &Path) {
        let bound = dir.is_absolute().then(|| dir.to_path_buf());
        match self.storage_dir.write() {
            Ok(mut guard) => *guard = bound,
            Err(poisoned) => *poisoned.into_inner() = bound,
        }
    }

    fn storage_dir(&self) -> Option<PathBuf> {
        match self.storage_dir.read() {
            Ok(guard) => guard.clone(),
            Err(poisoned) => poisoned.into_inner().clone(),
        }
    }

    fn snapshot_state(state: &ServiceState) -> RuntimeState {
        let mut ignores = BTreeMap::new();
        for (viewer, targets) in &state.ignores {
            if targets.is_empty() {
                continue;
            }
            let mut targets: Vec<String> = targets.iter().map(ToString::to_string).collect();
            targets.sort();
            ignores.insert(viewer.to_string(), targets);
        }
        let mut muted_players: Vec<String> =
            state.player_muted.iter().map(ToString::to_string).collect();
        muted_players.sort();
        let mut spies: Vec<String> = state.spies.iter().map(ToString::to_string).collect();
        spies.sort();
        RuntimeState {
            muted_players,
            ignores,
            spies,
        }
    }

    fn restore_state_values(state: &mut ServiceState, runtime: &RuntimeState) {
        state.player_muted = runtime
            .muted_players
            .iter()
            .filter_map(|id| PlayerId::parse_str(id).ok())
            .collect();
        state.spies = runtime
            .spies
            .iter()
            .filter_map(|id| PlayerId::parse_str(id).ok())
            .collect();
        state.ignores.clear();
        for (viewer, targets) in &runtime.ignores {
            let Ok(viewer) = PlayerId::parse_str(viewer) else {
                continue;
            };
            let targets: BTreeSet<PlayerId> = targets
                .iter()
                .filter_map(|target| PlayerId::parse_str(target).ok())
                .collect();
            if !targets.is_empty() {
                state.ignores.insert(viewer, targets);
            }
        }
    }

    fn write_state_file(&self, snapshot: &RuntimeState) {
        if let Some(dir) = self.storage_dir() {
            let _ = save_state_file(&dir, snapshot);
        }
    }

    /// Exports persistent runtime state (player mutes, ignores and spies).
    #[must_use]
    pub fn export_state(&self) -> RuntimeState {
        let state = self.lock_state();
        Self::snapshot_state(&state)
    }

    /// Imports persistent runtime state into the live service.
    pub fn import_state(&self, runtime: &RuntimeState) {
        let mut state = self.lock_state();
        Self::restore_state_values(&mut state, runtime);
        state.revision = state.revision.saturating_add(1);
    }

    /// Writes the bound state file immediately, if direct storage is configured.
    pub fn persist_state_file(&self) -> SdkResult<()> {
        let Some(dir) = self.storage_dir() else {
            return Ok(());
        };
        let snapshot = self.export_state();
        save_state_file(&dir, &snapshot)
    }

    fn now(&self) -> u64 {
        (self.clock)()
    }

    #[must_use]
    pub fn config(&self) -> ChatConfig {
        self.lock_state().config.clone()
    }

    pub fn replace_config(&self, config: ChatConfig) {
        let mut state = self.lock_state();
        state.config = config.normalized();
        state.revision = state.revision.saturating_add(1);
    }

    pub fn reload(&self, store: &dyn ConfigStore) -> SdkResult<ChatConfig> {
        let config = load_config(store)?;
        self.replace_config(config.clone());
        Ok(config)
    }

    pub fn persist(&self, store: &dyn ConfigStore) -> SdkResult<()> {
        let config = self.config();
        save_config(store, &config)
    }

    #[must_use]
    pub fn status(&self) -> ChatStatus {
        let state = self.lock_state();
        ChatStatus {
            config: state.config.clone(),
            channel_counts: state.channel_counts.clone(),
            total_messages: state.total_messages,
            rejected_total: state.rejected_total,
            muted: state.config.muted,
            slowmode_seconds: state.config.slowmode_seconds,
            recent_actions: state.recent_actions.iter().cloned().collect(),
        }
    }

    pub fn set_active_channel(&self, player: PlayerId, channel: Channel) {
        self.lock_state().active_channels.insert(player, channel);
    }

    #[must_use]
    pub fn active_channel(&self, player: PlayerId) -> Channel {
        self.lock_state()
            .active_channels
            .get(&player)
            .copied()
            .unwrap_or(Channel::Global)
    }

    /// Toggles ignoring `target` for `viewer`, returning whether the target is now ignored.
    pub fn toggle_ignore(&self, viewer: PlayerId, target: PlayerId) -> bool {
        if viewer == target {
            return false;
        }
        let (result, snapshot) = {
            let mut state = self.lock_state();
            let set = state.ignores.entry(viewer).or_default();
            let now_ignoring = if set.remove(&target) {
                false
            } else {
                set.insert(target);
                true
            };
            if set.is_empty() {
                state.ignores.remove(&viewer);
            }
            state.revision = state.revision.saturating_add(1);
            (now_ignoring, Self::snapshot_state(&state))
        };
        self.write_state_file(&snapshot);
        result
    }

    #[must_use]
    pub fn is_ignored(&self, viewer: PlayerId, sender: PlayerId) -> bool {
        self.lock_state()
            .ignores
            .get(&viewer)
            .is_some_and(|set| set.contains(&sender))
    }

    /// Records the last private-message partner for `/reply`.
    pub fn set_reply_target(&self, player: PlayerId, target: PlayerId) {
        self.lock_state().last_partners.insert(player, target);
    }

    /// Returns the last private-message partner for `player`.
    #[must_use]
    pub fn reply_target(&self, player: PlayerId) -> Option<PlayerId> {
        self.lock_state().last_partners.get(&player).copied()
    }

    /// Toggles social spy for `player`, returning whether it is now enabled.
    pub fn toggle_spy(&self, player: PlayerId) -> bool {
        let (enabled, snapshot) = {
            let mut state = self.lock_state();
            let enabled = if state.spies.remove(&player) {
                false
            } else {
                state.spies.insert(player);
                true
            };
            state.revision = state.revision.saturating_add(1);
            (enabled, Self::snapshot_state(&state))
        };
        self.write_state_file(&snapshot);
        enabled
    }

    #[must_use]
    pub fn is_spy(&self, player: PlayerId) -> bool {
        self.lock_state().spies.contains(&player)
    }

    #[must_use]
    pub fn is_player_muted(&self, player: PlayerId) -> bool {
        let state = self.lock_state();
        state.player_muted.contains(&player)
    }

    /// Applies length, mute, duplicate, slowmode and cooldown checks, then records acceptance.
    pub fn submit_message(
        &self,
        player: PlayerId,
        channel: Channel,
        raw: &str,
    ) -> Result<String, RejectReason> {
        let trimmed = raw.trim();
        let now = self.now();
        let mut state = self.lock_state();
        let result = evaluate_message(&mut state, player, channel, trimmed, now);
        if result.is_err() {
            state.rejected_total = state.rejected_total.saturating_add(1);
            state.revision = state.revision.saturating_add(1);
        }
        result
    }

    fn push_action(state: &mut ServiceState, line: String) {
        if state.recent_actions.len() >= MAX_RECENT_ACTIONS {
            state.recent_actions.pop_front();
        }
        state.recent_actions.push_back(line);
    }

    /// Sets slowmode seconds and returns the audit record for the moderation change.
    pub fn set_slowmode(&self, seconds: u64, actor: &str) -> AuditRecord {
        let now = self.now();
        let mut state = self.lock_state();
        let config = ChatConfig {
            slowmode_seconds: seconds,
            ..state.config.clone()
        }
        .normalized();
        state.config = config;
        let seconds = state.config.slowmode_seconds;
        state.revision = state.revision.saturating_add(1);
        let line = if seconds == 0 {
            format!("slowmode disabled by {actor}")
        } else {
            format!("slowmode set to {seconds}s by {actor}")
        };
        Self::push_action(&mut state, line);
        AuditRecord::new(PLUGIN_NAME, actor, "slowmode")
            .with_timestamp_millis(now)
            .with_target("global")
            .with_detail(format!("seconds={seconds}"))
            .with_success(true)
    }

    /// Toggles global chat mute and returns the new state plus its audit record.
    pub fn toggle_mute(&self, actor: &str) -> (bool, AuditRecord) {
        let now = self.now();
        let mut state = self.lock_state();
        let muted = !state.config.muted;
        state.config.muted = muted;
        state.revision = state.revision.saturating_add(1);
        let line = if muted {
            format!("chat muted by {actor}")
        } else {
            format!("chat unmuted by {actor}")
        };
        Self::push_action(&mut state, line);
        let record = AuditRecord::new(PLUGIN_NAME, actor, "mute")
            .with_timestamp_millis(now)
            .with_target("global")
            .with_detail(format!("muted={muted}"))
            .with_success(true);
        (muted, record)
    }

    /// Mutes or unmutes one player and returns the moderation audit record.
    pub fn set_player_muted(&self, target: PlayerId, muted: bool, actor: &str) -> AuditRecord {
        let now = self.now();
        let snapshot = {
            let mut state = self.lock_state();
            if muted {
                state.player_muted.insert(target);
            } else {
                state.player_muted.remove(&target);
            }
            state.revision = state.revision.saturating_add(1);
            let detail = format!("muted={muted}");
            Self::push_action(
                &mut state,
                format!("player {} {} by {actor}", target, detail),
            );
            Self::snapshot_state(&state)
        };
        self.write_state_file(&snapshot);
        let detail = format!("muted={muted}");
        AuditRecord::new(PLUGIN_NAME, actor, "player_mute")
            .with_timestamp_millis(now)
            .with_target(target.to_string())
            .with_detail(detail)
            .with_success(true)
    }

    /// Toggles one player's mute and returns the new state plus its audit record.
    pub fn toggle_player_muted(&self, target: PlayerId, actor: &str) -> (bool, AuditRecord) {
        let muted = !self.is_player_muted(target);
        let record = self.set_player_muted(target, muted, actor);
        (muted, record)
    }

    /// Builds the admin-console panel descriptor for chat stats and moderation state.
    #[must_use]
    pub fn panel_descriptor(&self) -> PanelDescriptor {
        let state = self.lock_state();
        let count = |channel: Channel| state.channel_counts.get(&channel).copied().unwrap_or(0);
        let rows = [Channel::Global, Channel::Local, Channel::Staff]
            .into_iter()
            .map(|channel| vec![channel.as_str().to_owned(), count(channel).to_string()])
            .collect();
        let log_lines: Vec<String> = if state.recent_actions.is_empty() {
            vec!["no moderation actions yet".to_owned()]
        } else {
            state.recent_actions.iter().cloned().collect()
        };
        let widgets = vec![
            PanelWidget::metric("messages_total", state.total_messages as f64),
            PanelWidget::metric("rejected_total", state.rejected_total as f64),
            PanelWidget::metric("channel_global", count(Channel::Global) as f64),
            PanelWidget::metric("channel_local", count(Channel::Local) as f64),
            PanelWidget::metric("channel_staff", count(Channel::Staff) as f64),
            PanelWidget::metric("slowmode_seconds", state.config.slowmode_seconds as f64),
            PanelWidget::metric("muted", if state.config.muted { 1.0 } else { 0.0 }),
            PanelWidget::metric("ignored_viewers", state.ignores.len() as f64),
            PanelWidget::metric("player_mutes", state.player_muted.len() as f64),
            PanelWidget::metric("spy_viewers", state.spies.len() as f64),
            PanelWidget::new(Component::text(format!(
                "muted={} slowmode={}s local_radius={:.0}m messages={} rejected={}",
                state.config.muted,
                state.config.slowmode_seconds,
                state.config.local_radius_blocks,
                state.total_messages,
                state.rejected_total
            ))),
            PanelWidget::Table {
                columns: vec!["channel".to_owned(), "messages".to_owned()],
                rows,
            },
            PanelWidget::log(log_lines),
        ];
        PanelDescriptor::new(PLUGIN_NAME, Component::text("Sunrise Chat"))
            .with_revision(state.revision)
            .with_widgets(widgets)
    }
}

fn normalize_content(trimmed: &str) -> String {
    trimmed
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_ascii_lowercase()
}

fn evaluate_message(
    state: &mut ServiceState,
    player: PlayerId,
    channel: Channel,
    trimmed: &str,
    now: u64,
) -> Result<String, RejectReason> {
    if trimmed.is_empty() {
        return Err(RejectReason::Empty);
    }
    if trimmed.chars().count() > state.config.max_message_length {
        return Err(RejectReason::TooLong {
            max: state.config.max_message_length,
        });
    }
    if state.config.muted || state.player_muted.contains(&player) {
        return Err(RejectReason::Muted);
    }
    let normalized = normalize_content(trimmed);
    if let Some(last) = state.last_messages.get(&player)
        && last.normalized == normalized
        && now.saturating_sub(last.at_ms) < state.config.duplicate_window_ms
    {
        return Err(RejectReason::Duplicate);
    }
    let elapsed = state
        .last_sent
        .get(&player)
        .map(|sent| now.saturating_sub(*sent))
        .unwrap_or(u64::MAX);
    let slow_ms = state.config.slowmode_seconds.saturating_mul(1_000);
    if slow_ms > 0 && elapsed < slow_ms {
        return Err(RejectReason::Slowmode {
            wait_ms: slow_ms - elapsed,
        });
    }
    if state.config.cooldown_ms > 0 && elapsed < state.config.cooldown_ms {
        return Err(RejectReason::Cooldown {
            wait_ms: state.config.cooldown_ms - elapsed,
        });
    }
    state.last_sent.insert(player, now);
    state.last_messages.insert(
        player,
        LastMessage {
            normalized,
            at_ms: now,
        },
    );
    let count = state.channel_counts.entry(channel).or_insert(0);
    *count = count.saturating_add(1);
    state.total_messages = state.total_messages.saturating_add(1);
    state.revision = state.revision.saturating_add(1);
    Ok(trimmed.to_owned())
}

/// Records an audit event into an optional host `AuditSink`.
pub fn record_audit(sink: Option<&mut dyn AuditSink>, record: &AuditRecord) -> SdkResult<()> {
    match sink {
        Some(sink) => sink.record(record.clone()),
        None => Ok(()),
    }
}

/// Delivers one request through a host `ChatDeliveryHost`.
pub fn deliver_to_host(host: &mut dyn ChatDeliveryHost, delivery: ChatDelivery) -> usize {
    host.deliver_chat(delivery).unwrap_or(0)
}

/// Delivers through `ChatDeliveryHost` when available, otherwise to each recipient player.
pub fn deliver_chat(server: &mut dyn ServerContext, delivery: &ChatDelivery) -> usize {
    if let Some(host) = server.chat_delivery_host() {
        return deliver_to_host(host, delivery.clone());
    }
    let message = delivery.message.clone();
    let mut delivered = 0usize;
    for recipient in &delivery.recipients {
        if server.with_player(*recipient, &mut |player| player.send_component(&message)) {
            delivered = delivered.saturating_add(1);
        }
    }
    delivered
}

fn in_local_range(a: &Location, b: &Location, radius: f64) -> bool {
    if a.world != b.world {
        return false;
    }
    let dx = a.x - b.x;
    let dy = a.y - b.y;
    let dz = a.z - b.z;
    dx * dx + dy * dy + dz * dz <= radius * radius
}

fn channel_recipients(
    service: &ChatService,
    server: &mut dyn ServerContext,
    sender: PlayerId,
    channel: Channel,
    online: &[PlayerRef],
) -> Vec<PlayerId> {
    let sender_location = if channel == Channel::Local {
        let mut location: Option<Location> = None;
        let _ = server.with_player(sender, &mut |player| {
            location = Some(player.location());
        });
        location
    } else {
        None
    };
    let radius = service.config().local_radius_blocks;
    let mut candidates = Vec::new();
    match channel {
        Channel::Global => {
            candidates.extend(online.iter().map(|player| player.id));
        }
        Channel::Local => {
            for entry in online {
                if entry.id == sender {
                    candidates.push(entry.id);
                    continue;
                }
                let Some(sender_loc) = &sender_location else {
                    continue;
                };
                let mut recipient_loc: Option<Location> = None;
                let _ = server.with_player(entry.id, &mut |player| {
                    recipient_loc = Some(player.location());
                });
                if let Some(loc) = recipient_loc
                    && in_local_range(sender_loc, &loc, radius)
                {
                    candidates.push(entry.id);
                }
            }
        }
        Channel::Staff => {
            let permissions = server.permissions();
            for entry in online {
                if entry.id == sender || permissions.has_permission(entry.id, STAFF_PERMISSION) {
                    candidates.push(entry.id);
                }
            }
        }
    }
    candidates
        .into_iter()
        .filter(|recipient| *recipient == sender || !service.is_ignored(*recipient, sender))
        .collect()
}

/// Routes a chat message through anti-spam, permission, recipient and delivery seams.
pub fn process_chat_message(
    service: &ChatService,
    server: &mut dyn ServerContext,
    sender: PlayerId,
    sender_name: &str,
    channel: Channel,
    raw: &str,
) -> ChatOutcome {
    if channel == Channel::Staff
        && !server
            .permissions()
            .has_permission(sender, STAFF_PERMISSION)
    {
        return ChatOutcome::Rejected(RejectReason::ChannelDenied);
    }
    let message = match service.submit_message(sender, channel, raw) {
        Ok(message) => message,
        Err(reason) => return ChatOutcome::Rejected(reason),
    };
    let online = server.online_players();
    let online_names: Vec<String> = online.iter().map(|player| player.name.clone()).collect();
    let recipients = channel_recipients(service, server, sender, channel, &online);
    let resolved_message = resolve_external_placeholders(server, sender, &message);
    let config = service.config();
    let rendered = match config.format_for(channel.as_str()) {
        Some(template) => {
            let template = resolve_external_placeholders(server, sender, template);
            format_with_template(
                &template,
                channel,
                sender_name,
                &resolved_message,
                &online_names,
            )
        }
        None => format_chat_message(channel, sender_name, &resolved_message, &online_names),
    };
    let delivery = ChatDelivery::new(recipients.clone(), rendered)
        .with_channel(ChatChannel::Chat)
        .with_sender(sender);
    let delivered = deliver_chat(server, &delivery);
    ChatOutcome::Delivered {
        channel,
        recipients: recipients.len(),
        delivered,
        message,
    }
}

fn resolve_external_placeholders(
    server: &dyn ServerContext,
    viewer: PlayerId,
    text: &str,
) -> String {
    let Some(resolver) = server.services().get::<Arc<dyn PlaceholderResolver>>() else {
        return text.to_owned();
    };
    resolver.resolve(Some(viewer), text)
}

fn persist_runtime_state(service: &ChatService, server: &dyn ServerContext) -> SdkResult<()> {
    let store = ScopedConfigStore::new(server.config(), PLUGIN_NAME);
    save_state(&store, &service.export_state())
}

fn actor_player(actor: &sunrise_plugin_sdk::actor::CommandActor) -> Option<(PlayerId, String)> {
    actor
        .player_ref()
        .map(|player| (player.id, player.name.clone()))
}

fn persist_config(service: &ChatService, server: &dyn ServerContext) -> SdkResult<()> {
    let store = ScopedConfigStore::new(server.config(), PLUGIN_NAME);
    service.persist(&store)
}

/// Registers all plugin commands on the host.
pub fn register_commands(ctx: &mut PluginContext<'_>, service: Arc<ChatService>) -> SdkResult<()> {
    let ch_service = Arc::clone(&service);
    ctx.register_command(
        CommandSpec::new(COMMAND_CHANNEL)
            .description("Switch your active chat channel")
            .usage("/ch <channel:word>")
            .arg(
                ArgSpec::required("channel")
                    .with_type(ArgumentType::Word)
                    .with_suggestions(["global", "local", "staff"]),
            ),
        Box::new(move |command_ctx, server, sink| {
            handle_channel_command(&ch_service, command_ctx, server, sink)
        }),
    )?;

    for (name, description, channel) in [
        (
            COMMAND_GLOBAL,
            "Send a message to the global channel",
            Channel::Global,
        ),
        (
            COMMAND_LOCAL,
            "Send a message to the local channel",
            Channel::Local,
        ),
        (
            COMMAND_STAFF,
            "Send a message to the staff channel",
            Channel::Staff,
        ),
    ] {
        let send_service = Arc::clone(&service);
        let mut spec = CommandSpec::new(name)
            .description(description)
            .usage(format!("/{name} <message:string>"))
            .arg(ArgSpec::required("message").with_type(ArgumentType::GreedyString));
        if channel == Channel::Staff {
            spec = spec.permission(STAFF_PERMISSION);
        }
        ctx.register_command(
            spec,
            Box::new(move |command_ctx, server, sink| {
                handle_send_command(&send_service, command_ctx, server, sink, channel)
            }),
        )?;
    }

    let ignore_service = Arc::clone(&service);
    ctx.register_command(
        CommandSpec::new(COMMAND_IGNORE)
            .description("Toggle ignoring another player's chat messages")
            .usage("/ignore <player:word>")
            .arg(ArgSpec::required("player").with_type(ArgumentType::Word)),
        Box::new(move |command_ctx, server, sink| {
            handle_ignore_command(&ignore_service, command_ctx, server, sink)
        }),
    )?;

    let msg_service = Arc::clone(&service);
    ctx.register_command(
        CommandSpec::new(COMMAND_MESSAGE)
            .alias("tell")
            .alias("whisper")
            .alias("w")
            .description("Send a private message")
            .usage("/msg <player:word> <message:string>")
            .arg(ArgSpec::required("player").with_type(ArgumentType::Word))
            .arg(ArgSpec::required("message").with_type(ArgumentType::GreedyString)),
        Box::new(move |command_ctx, server, sink| {
            handle_message_command(&msg_service, command_ctx, server, sink)
        }),
    )?;

    let reply_service = Arc::clone(&service);
    ctx.register_command(
        CommandSpec::new(COMMAND_REPLY)
            .alias("r")
            .description("Reply to your last private-message partner")
            .usage("/reply <message:string>")
            .arg(ArgSpec::required("message").with_type(ArgumentType::GreedyString)),
        Box::new(move |command_ctx, server, sink| {
            handle_reply_command(&reply_service, command_ctx, server, sink)
        }),
    )?;

    let spy_service = Arc::clone(&service);
    ctx.register_command(
        CommandSpec::new(COMMAND_SPY)
            .alias("socialspy")
            .description("Toggle viewing private messages")
            .usage("/spy"),
        Box::new(move |command_ctx, server, sink| {
            handle_spy_command(&spy_service, command_ctx, server, sink)
        }),
    )?;

    let admin_service = Arc::clone(&service);
    ctx.register_command(
        CommandSpec::new(COMMAND_ADMIN)
            .permission(ADMIN_PERMISSION)
            .description("Moderation controls for chat slowmode and mute")
            .usage("/chat <subcommand:choice>")
            .subcommand(
                CommandSpec::new("slowmode")
                    .description("Set chat slowmode in seconds (0 disables)")
                    .usage("/chat slowmode <seconds:int>")
                    .arg(
                        ArgSpec::required("seconds").with_type(ArgumentType::Integer {
                            min: 0,
                            max: i32::try_from(MAX_SLOWMODE_SECONDS).unwrap_or(i32::MAX),
                        }),
                    ),
            )
            .subcommand(
                CommandSpec::new("mute")
                    .description("Toggle global chat mute or mute one player")
                    .usage("/chat mute [player]")
                    .arg(ArgSpec::optional("player").with_type(ArgumentType::Word)),
            ),
        Box::new(move |command_ctx, server, sink| {
            handle_admin_command(&admin_service, command_ctx, server, sink)
        }),
    )?;

    Ok(())
}

fn handle_channel_command(
    service: &ChatService,
    ctx: &CommandContext<'_>,
    server: &mut dyn ServerContext,
    sink: &mut dyn sunrise_plugin_sdk::actor::MessageSink,
) -> CommandResult {
    let Some((player, _)) = actor_player(ctx.actor) else {
        let message = format!("{CHAT_PREFIX} Player-only command.");
        sink.send_message(&message);
        return CommandResult::Error(message);
    };
    let Some(raw_channel) = ctx.args.first() else {
        return CommandResult::Usage("/ch <channel:word>".to_owned());
    };
    let Some(channel) = Channel::parse(raw_channel) else {
        let usage = "/ch <channel:word> (global|local|staff)";
        sink.send_message(usage);
        return CommandResult::Usage(usage.to_owned());
    };
    if channel == Channel::Staff
        && !ctx
            .actor
            .has_permission(server.permissions(), STAFF_PERMISSION)
    {
        let message = format!("{CHAT_PREFIX} You do not have permission to use the staff channel.");
        sink.send_message(&message);
        return CommandResult::Error(message);
    }
    service.set_active_channel(player, channel);
    let message = format!("{CHAT_PREFIX} Active channel set to {}.", channel.as_str());
    sink.send_message(&message);
    CommandResult::Ok(Some(message))
}

fn handle_send_command(
    service: &ChatService,
    ctx: &CommandContext<'_>,
    server: &mut dyn ServerContext,
    sink: &mut dyn sunrise_plugin_sdk::actor::MessageSink,
    channel: Channel,
) -> CommandResult {
    let Some((player, name)) = actor_player(ctx.actor) else {
        let message = format!("{CHAT_PREFIX} Player-only command.");
        sink.send_message(&message);
        return CommandResult::Error(message);
    };
    let raw = ctx.args.join(" ");
    match process_chat_message(service, server, player, &name, channel, &raw) {
        ChatOutcome::Delivered { .. } => CommandResult::Ok(None),
        ChatOutcome::Rejected(reason) => {
            let message = format!("{CHAT_PREFIX} {}", reason.feedback());
            sink.send_message(&message);
            CommandResult::Error(message)
        }
    }
}

fn handle_ignore_command(
    service: &ChatService,
    ctx: &CommandContext<'_>,
    server: &mut dyn ServerContext,
    sink: &mut dyn sunrise_plugin_sdk::actor::MessageSink,
) -> CommandResult {
    let Some((viewer, _)) = actor_player(ctx.actor) else {
        let message = format!("{CHAT_PREFIX} Player-only command.");
        sink.send_message(&message);
        return CommandResult::Error(message);
    };
    let Some(raw_name) = ctx.args.first() else {
        return CommandResult::Usage("/ignore <player:word>".to_owned());
    };
    let target_id = server.player_by_name(raw_name).or_else(|| {
        server
            .offline_player_by_name(raw_name)
            .map(|player| player.id())
    });
    let Some(target_id) = target_id else {
        let message = format!("{CHAT_PREFIX} Player '{raw_name}' was not found.");
        sink.send_message(&message);
        return CommandResult::Error(message);
    };
    if target_id == viewer {
        let message = format!("{CHAT_PREFIX} You cannot ignore yourself.");
        sink.send_message(&message);
        return CommandResult::Error(message);
    }
    let now_ignoring = service.toggle_ignore(viewer, target_id);
    if let Err(err) = persist_runtime_state(service, server) {
        let message = format!("{CHAT_PREFIX} Failed to persist ignore state: {err}");
        sink.send_message(&message);
        return CommandResult::Error(message);
    }
    let display = server
        .online_players()
        .into_iter()
        .find(|player| player.id == target_id)
        .map(|player| player.name)
        .or_else(|| {
            server
                .offline_player(target_id)
                .and_then(|player| player.name().map(str::to_owned))
        })
        .unwrap_or_else(|| raw_name.clone());
    let message = if now_ignoring {
        format!("{CHAT_PREFIX} Ignoring {display}.")
    } else {
        format!("{CHAT_PREFIX} No longer ignoring {display}.")
    };
    sink.send_message(&message);
    CommandResult::Ok(Some(message))
}

fn send_private_message(
    service: &ChatService,
    server: &mut dyn ServerContext,
    sender: PlayerId,
    sender_name: &str,
    target_id: PlayerId,
    target_name: &str,
    raw: &str,
) -> Result<(), String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("Message cannot be empty.".to_owned());
    }
    let config = service.config();
    if trimmed.chars().count() > config.max_message_length {
        return Err(format!(
            "Message exceeds the maximum length of {} characters.",
            config.max_message_length
        ));
    }
    if config.muted || service.is_player_muted(sender) {
        return Err("Chat is currently muted.".to_owned());
    }
    if service.is_ignored(target_id, sender) {
        return Err(format!("{target_name} is ignoring you."));
    }
    let resolved_message = resolve_external_placeholders(server, sender, trimmed);
    let template = config
        .format_for("msg")
        .unwrap_or("[MSG] %sender% -> %target%: %message%")
        .to_owned();
    let template = resolve_external_placeholders(server, sender, &template);
    let rendered = format_direct_message(&template, sender_name, target_name, &resolved_message);
    let recipients = if target_id == sender {
        vec![target_id]
    } else {
        vec![target_id, sender]
    };
    let delivery = ChatDelivery::new(recipients, rendered)
        .with_channel(ChatChannel::Private)
        .with_sender(sender);
    deliver_chat(server, &delivery);

    let spy_template = config
        .format_for("spy")
        .unwrap_or("[SPY] %sender% -> %target%: %message%")
        .to_owned();
    let spy_template = resolve_external_placeholders(server, sender, &spy_template);
    let spy_rendered =
        format_direct_message(&spy_template, sender_name, target_name, &resolved_message);
    let spies: Vec<PlayerId> = server
        .online_player_ids()
        .into_iter()
        .filter(|id| *id != sender && *id != target_id && service.is_spy(*id))
        .collect();
    for spy in spies {
        server.with_player(spy, &mut |player| player.send_component(&spy_rendered));
    }

    service.set_reply_target(sender, target_id);
    service.set_reply_target(target_id, sender);
    Ok(())
}

fn handle_message_command(
    service: &ChatService,
    ctx: &CommandContext<'_>,
    server: &mut dyn ServerContext,
    sink: &mut dyn sunrise_plugin_sdk::actor::MessageSink,
) -> CommandResult {
    let Some((sender, sender_name)) = actor_player(ctx.actor) else {
        let message = format!("{CHAT_PREFIX} Player-only command.");
        sink.send_message(&message);
        return CommandResult::Error(message);
    };
    let Some(raw_target) = ctx.args.first() else {
        return CommandResult::Usage("/msg <player:word> <message:string>".to_owned());
    };
    if ctx.args.len() < 2 {
        return CommandResult::Usage("/msg <player:word> <message:string>".to_owned());
    }
    let Some(target) = server
        .online_players()
        .into_iter()
        .find(|player| player.name.eq_ignore_ascii_case(raw_target))
    else {
        let message = format!("{CHAT_PREFIX} Player '{raw_target}' is not online.");
        sink.send_message(&message);
        return CommandResult::Error(message);
    };
    let raw = ctx.args[1..].join(" ");
    match send_private_message(
        service,
        server,
        sender,
        &sender_name,
        target.id,
        &target.name,
        &raw,
    ) {
        Ok(()) => CommandResult::Ok(None),
        Err(error) => {
            let message = format!("{CHAT_PREFIX} {error}");
            sink.send_message(&message);
            CommandResult::Error(message)
        }
    }
}

fn handle_reply_command(
    service: &ChatService,
    ctx: &CommandContext<'_>,
    server: &mut dyn ServerContext,
    sink: &mut dyn sunrise_plugin_sdk::actor::MessageSink,
) -> CommandResult {
    let Some((sender, sender_name)) = actor_player(ctx.actor) else {
        let message = format!("{CHAT_PREFIX} Player-only command.");
        sink.send_message(&message);
        return CommandResult::Error(message);
    };
    let Some(target_id) = service.reply_target(sender) else {
        let message = format!("{CHAT_PREFIX} You have no one to reply to.");
        sink.send_message(&message);
        return CommandResult::Error(message);
    };
    let Some(target) = server
        .online_players()
        .into_iter()
        .find(|player| player.id == target_id)
    else {
        let message = format!("{CHAT_PREFIX} That player is no longer online.");
        sink.send_message(&message);
        return CommandResult::Error(message);
    };
    let raw = ctx.args.join(" ");
    match send_private_message(
        service,
        server,
        sender,
        &sender_name,
        target.id,
        &target.name,
        &raw,
    ) {
        Ok(()) => CommandResult::Ok(None),
        Err(error) => {
            let message = format!("{CHAT_PREFIX} {error}");
            sink.send_message(&message);
            CommandResult::Error(message)
        }
    }
}

fn handle_spy_command(
    service: &ChatService,
    ctx: &CommandContext<'_>,
    server: &mut dyn ServerContext,
    sink: &mut dyn sunrise_plugin_sdk::actor::MessageSink,
) -> CommandResult {
    let Some((player, _)) = actor_player(ctx.actor) else {
        let message = format!("{CHAT_PREFIX} Player-only command.");
        sink.send_message(&message);
        return CommandResult::Error(message);
    };
    let allowed = ctx
        .actor
        .has_permission(server.permissions(), SPY_PERMISSION)
        || ctx
            .actor
            .has_permission(server.permissions(), ADMIN_PERMISSION);
    if !allowed {
        let message = format!("{CHAT_PREFIX} You do not have permission to use social spy.");
        sink.send_message(&message);
        return CommandResult::Denied(SPY_PERMISSION.to_owned());
    }
    let enabled = service.toggle_spy(player);
    if let Err(err) = persist_runtime_state(service, server) {
        let message = format!("{CHAT_PREFIX} Failed to persist spy state: {err}");
        sink.send_message(&message);
        return CommandResult::Error(message);
    }
    let message = if enabled {
        format!("{CHAT_PREFIX} Social spy enabled.")
    } else {
        format!("{CHAT_PREFIX} Social spy disabled.")
    };
    sink.send_message(&message);
    CommandResult::Ok(Some(message))
}

fn handle_admin_command(
    service: &ChatService,
    ctx: &CommandContext<'_>,
    server: &mut dyn ServerContext,
    sink: &mut dyn sunrise_plugin_sdk::actor::MessageSink,
) -> CommandResult {
    match ctx.args.first().map(String::as_str) {
        Some("slowmode") => {
            let Some(raw) = ctx.args.get(1) else {
                return CommandResult::Usage("/chat slowmode <seconds:int>".to_owned());
            };
            let Ok(seconds) = raw.parse::<u64>() else {
                let usage = "/chat slowmode <seconds:int>";
                sink.send_message(usage);
                return CommandResult::Usage(usage.to_owned());
            };
            if seconds > MAX_SLOWMODE_SECONDS {
                let usage = "/chat slowmode <seconds:int> (0-3600)";
                sink.send_message(usage);
                return CommandResult::Usage(usage.to_owned());
            }
            let record = service.set_slowmode(seconds, ctx.actor.name());
            let _ = record_audit(server.audit_sink(), &record);
            if let Err(err) = persist_config(service, server) {
                let message = format!("{CHAT_PREFIX} Failed to persist configuration: {err}");
                sink.send_message(&message);
                return CommandResult::Error(message);
            }
            let message = if seconds == 0 {
                format!("{CHAT_PREFIX} Slowmode disabled.")
            } else {
                format!("{CHAT_PREFIX} Slowmode set to {seconds}s.")
            };
            sink.send_message(&message);
            CommandResult::Ok(Some(message))
        }
        Some("mute") => {
            if let Some(raw_target) = ctx.args.get(1) {
                let target_id = server.player_by_name(raw_target).or_else(|| {
                    server
                        .offline_player_by_name(raw_target)
                        .map(|player| player.id())
                });
                let Some(target_id) = target_id else {
                    let message = format!("{CHAT_PREFIX} Player '{raw_target}' was not found.");
                    sink.send_message(&message);
                    return CommandResult::Error(message);
                };
                let display = server
                    .online_players()
                    .into_iter()
                    .find(|player| player.id == target_id)
                    .map(|player| player.name)
                    .or_else(|| {
                        server
                            .offline_player(target_id)
                            .and_then(|player| player.name().map(str::to_owned))
                    })
                    .unwrap_or_else(|| raw_target.clone());
                let (muted, record) = service.toggle_player_muted(target_id, ctx.actor.name());
                let _ = record_audit(server.audit_sink(), &record);
                if let Err(err) = persist_runtime_state(service, server) {
                    let message = format!("{CHAT_PREFIX} Failed to persist mute state: {err}");
                    sink.send_message(&message);
                    return CommandResult::Error(message);
                }
                let message = if muted {
                    format!("{CHAT_PREFIX} {display} is now muted.")
                } else {
                    format!("{CHAT_PREFIX} {display} is now unmuted.")
                };
                sink.send_message(&message);
                return CommandResult::Ok(Some(message));
            }
            let (muted, record) = service.toggle_mute(ctx.actor.name());
            let _ = record_audit(server.audit_sink(), &record);
            if let Err(err) = persist_config(service, server) {
                let message = format!("{CHAT_PREFIX} Failed to persist configuration: {err}");
                sink.send_message(&message);
                return CommandResult::Error(message);
            }
            let message = if muted {
                format!("{CHAT_PREFIX} Chat is now muted.")
            } else {
                format!("{CHAT_PREFIX} Chat is now unmuted.")
            };
            sink.send_message(&message);
            CommandResult::Ok(Some(message))
        }
        Some(other) => {
            let usage = format!(
                "{CHAT_PREFIX} Unknown subcommand '{other}'. Usage: /chat <subcommand:choice>"
            );
            sink.send_message(&usage);
            CommandResult::Usage("/chat <subcommand:choice>".to_owned())
        }
        None => {
            let usage = format!("{CHAT_PREFIX} Usage: /chat <subcommand:choice>");
            sink.send_message(&usage);
            CommandResult::Usage("/chat <subcommand:choice>".to_owned())
        }
    }
}

/// Loads or initializes the persisted chat configuration for a plugin enable.
pub(crate) fn initialize_config(
    plugin: &SunriseChatPlugin,
    ctx: &mut PluginContext<'_>,
) -> SdkResult<()> {
    let store = ctx.config();
    if store.exists(crate::config::CONFIG_PATH) {
        match load_config(&store) {
            Ok(config) => plugin.service().replace_config(config),
            Err(err) => ctx.logger().warn(
                PLUGIN_NAME,
                &format!("failed to load config, keeping current: {err}"),
            ),
        }
    } else {
        save_config(&store, &plugin.service().config())?;
    }
    let data_dir = ctx.data_dir();
    plugin.service().bind_storage_dir(&data_dir);
    let direct_state = if data_dir.is_absolute() {
        load_state_file(&data_dir).unwrap_or_else(|err| {
            ctx.logger().warn(
                PLUGIN_NAME,
                &format!("failed to load chat state file: {err}"),
            );
            None
        })
    } else {
        None
    };
    if let Some(state) = direct_state {
        plugin.service().import_state(&state);
    } else if store.exists(crate::config::STATE_PATH) {
        match load_state(&store) {
            Ok(state) => plugin.service().import_state(&state),
            Err(err) => ctx.logger().warn(
                PLUGIN_NAME,
                &format!("failed to load persisted chat state: {err}"),
            ),
        }
    }
    Ok(())
}

/// Subscribes the plugin's chat routing handler on enable.
pub(crate) fn register_chat_handler(ctx: &mut PluginContext<'_>, service: Arc<ChatService>) {
    ctx.subscribe_cancellable::<AsyncChatEvent>(
        EventPriority::High,
        false,
        move |event, server| {
            if event.cancelled {
                return;
            }
            event.set_cancelled(true);
            let sender = event.player;
            let raw = event.message.to_plain_text();
            let name = server
                .online_players()
                .into_iter()
                .find(|player| player.id == sender)
                .map(|player| player.name)
                .unwrap_or_else(|| sender.to_string());
            let channel = service.active_channel(sender);
            if let ChatOutcome::Rejected(reason) =
                process_chat_message(&service, server, sender, &name, channel, &raw)
            {
                let notice = Component::text(format!("{CHAT_PREFIX} {}", reason.feedback()));
                let _ = server.with_player(sender, &mut |player| {
                    player.send_component(&notice);
                });
            }
        },
    );
}

pub(crate) fn enable_plugin(
    plugin: &SunriseChatPlugin,
    ctx: &mut PluginContext<'_>,
) -> SdkResult<()> {
    initialize_config(plugin, ctx)?;
    ctx.register_service(Arc::clone(&plugin.service()))?;
    register_chat_handler(ctx, Arc::clone(&plugin.service()));
    register_commands(ctx, Arc::clone(&plugin.service()))?;
    ctx.logger().info(PLUGIN_NAME, "enabled");
    Ok(())
}

pub(crate) fn disable_plugin(
    plugin: &SunriseChatPlugin,
    ctx: &mut PluginContext<'_>,
) -> SdkResult<()> {
    let store = ctx.config();
    let result = plugin
        .service()
        .persist(&store)
        .and_then(|()| save_state(&store, &plugin.service().export_state()));
    let file_result = plugin.service().persist_state_file();
    ctx.logger().info(PLUGIN_NAME, "disabled");
    result.and(file_result)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::build_delivery;
    use std::sync::atomic::{AtomicU64, Ordering};

    use sunrise_plugin_sdk::component::NamedColor;
    use sunrise_plugin_sdk::ops::AuditRecord;

    fn manual_clock() -> (Arc<AtomicU64>, Arc<dyn Fn() -> u64 + Send + Sync>) {
        let now = Arc::new(AtomicU64::new(10_000));
        let clock_now = Arc::clone(&now);
        let clock: Arc<dyn Fn() -> u64 + Send + Sync> =
            Arc::new(move || clock_now.load(Ordering::SeqCst));
        (now, clock)
    }

    fn player(byte: u8) -> PlayerId {
        PlayerId::from_bytes([byte; 16])
    }

    #[test]
    fn submit_enforces_empty_length_duplicate_cooldown_and_slowmode() {
        let (now, clock) = manual_clock();
        let service = ChatService::with_clock(
            ChatConfig {
                cooldown_ms: 1_000,
                duplicate_window_ms: 5_000,
                max_message_length: 10,
                ..ChatConfig::default()
            },
            clock,
        );
        let alice = player(1);
        assert_eq!(
            service.submit_message(alice, Channel::Global, "   "),
            Err(RejectReason::Empty)
        );
        assert_eq!(
            service.submit_message(alice, Channel::Global, "01234567890"),
            Err(RejectReason::TooLong { max: 10 })
        );
        assert_eq!(
            service.submit_message(alice, Channel::Global, "hello"),
            Ok("hello".to_owned())
        );
        assert_eq!(
            service.submit_message(alice, Channel::Global, "hello"),
            Err(RejectReason::Duplicate)
        );
        now.store(10_500, Ordering::SeqCst);
        assert_eq!(
            service.submit_message(alice, Channel::Global, "other"),
            Err(RejectReason::Cooldown { wait_ms: 500 })
        );
        now.store(11_000, Ordering::SeqCst);
        assert_eq!(
            service.submit_message(alice, Channel::Global, "other"),
            Ok("other".to_owned())
        );
        service.set_slowmode(3, "Admin");
        now.store(12_000, Ordering::SeqCst);
        assert_eq!(
            service.submit_message(alice, Channel::Global, "slow"),
            Err(RejectReason::Slowmode { wait_ms: 2_000 })
        );
        now.store(14_000, Ordering::SeqCst);
        assert_eq!(
            service.submit_message(alice, Channel::Global, "slow"),
            Ok("slow".to_owned())
        );
        assert_eq!(service.status().rejected_total, 5);
    }

    #[test]
    fn mute_and_player_mute_block_chat_and_emit_audit_records() {
        let (_now, clock) = manual_clock();
        let service = ChatService::with_clock(ChatConfig::default(), clock);
        let alice = player(1);
        let (muted, record) = service.toggle_mute("Admin");
        assert!(muted);
        assert_eq!(record.action, "mute");
        assert_eq!(record.actor, "Admin");
        assert_eq!(record.plugin, PLUGIN_NAME);
        assert_eq!(
            service.submit_message(alice, Channel::Global, "hello"),
            Err(RejectReason::Muted)
        );
        let (muted, _) = service.toggle_mute("Admin");
        assert!(!muted);
        let record = service.set_player_muted(alice, true, "Admin");
        assert_eq!(record.action, "player_mute");
        assert_eq!(
            service.submit_message(alice, Channel::Global, "hello"),
            Err(RejectReason::Muted)
        );
        let _ = service.set_player_muted(alice, false, "Admin");
        assert!(
            service
                .submit_message(alice, Channel::Global, "hello")
                .is_ok()
        );
    }

    #[test]
    fn ignore_toggle_filters_only_the_viewer() {
        let service = ChatService::new(ChatConfig::default());
        let alice = player(1);
        let bob = player(2);
        assert!(!service.is_ignored(alice, bob));
        assert!(service.toggle_ignore(alice, bob));
        assert!(service.is_ignored(alice, bob));
        assert!(!service.is_ignored(bob, alice));
        assert!(!service.toggle_ignore(bob, bob));
        assert!(!service.toggle_ignore(alice, bob));
        assert!(!service.is_ignored(alice, bob));
    }

    struct FakeDeliveryHost {
        deliveries: Vec<ChatDelivery>,
    }

    impl ChatDeliveryHost for FakeDeliveryHost {
        fn deliver_chat(&mut self, delivery: ChatDelivery) -> SdkResult<usize> {
            let accepted = delivery.recipients.len();
            self.deliveries.push(delivery);
            Ok(accepted)
        }
    }

    struct FakeAuditSink {
        records: Vec<AuditRecord>,
    }

    impl AuditSink for FakeAuditSink {
        fn record(&mut self, record: AuditRecord) -> SdkResult<()> {
            self.records.push(record);
            Ok(())
        }
    }

    #[test]
    fn delivery_host_receives_scoped_request() -> SdkResult<()> {
        let mut host = FakeDeliveryHost {
            deliveries: Vec::new(),
        };
        let alice = player(1);
        let bob = player(2);
        let delivery = build_delivery(
            Channel::Global,
            alice,
            "Alice",
            "hello @Bob",
            vec![alice, bob],
            &["Alice".to_owned(), "Bob".to_owned()],
        );
        let accepted = deliver_to_host(&mut host, delivery);
        assert_eq!(accepted, 2);
        assert_eq!(host.deliveries.len(), 1);
        let sent = &host.deliveries[0];
        assert_eq!(sent.sender, Some(alice));
        assert_eq!(sent.recipients, vec![alice, bob]);
        assert_eq!(
            sent.message.to_plain_text(),
            "[G] Alice: hello @Bob [global]"
        );
        Ok(())
    }

    #[test]
    fn audit_sink_records_moderation_action() -> SdkResult<()> {
        let (_now, clock) = manual_clock();
        let service = ChatService::with_clock(ChatConfig::default(), clock);
        let record = service.set_slowmode(7, "Admin");
        let mut sink = FakeAuditSink {
            records: Vec::new(),
        };
        record_audit(Some(&mut sink), &record)?;
        assert_eq!(sink.records, vec![record]);
        assert_eq!(sink.records[0].detail.as_deref(), Some("seconds=7"));
        Ok(())
    }

    #[test]
    fn panel_descriptor_exposes_stats_slowmode_and_actions() {
        let (_now, clock) = manual_clock();
        let service = ChatService::with_clock(ChatConfig::default(), clock);
        let alice = player(1);
        assert!(
            service
                .submit_message(alice, Channel::Global, "hello")
                .is_ok()
        );
        service.set_slowmode(4, "Admin");
        let _ = service.toggle_mute("Admin");
        let panel = service.panel_descriptor();
        assert_eq!(panel.id, PLUGIN_NAME);
        let metric = |label: &str| {
            panel.widgets.iter().find_map(|widget| match widget {
                PanelWidget::Metric {
                    label: name, value, ..
                } if name == label => Some(*value),
                _ => None,
            })
        };
        assert_eq!(metric("messages_total"), Some(1.0));
        assert_eq!(metric("channel_global"), Some(1.0));
        assert_eq!(metric("slowmode_seconds"), Some(4.0));
        assert_eq!(metric("muted"), Some(1.0));
        let log = panel.widgets.iter().find_map(|widget| match widget {
            PanelWidget::Log { lines } => Some(lines.clone()),
            _ => None,
        });
        let log = match log {
            Some(lines) => lines,
            None => panic!("log widget missing"),
        };
        assert!(log.iter().any(|line| line.contains("slowmode set to 4s")));
        assert!(log.iter().any(|line| line.contains("chat muted")));
    }

    #[test]
    fn formatting_uses_channel_colors_and_metadata() {
        let line =
            crate::engine::format_chat_message(Channel::Staff, "Mod", "hi", &["Mod".to_owned()]);
        assert_eq!(line.to_plain_text(), "[SC] Mod: hi [staff]");
        assert_eq!(
            line.color,
            Some(sunrise_plugin_sdk::component::TextColor::Named(
                NamedColor::Aqua
            ))
        );
    }
}
