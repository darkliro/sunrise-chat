//! End-to-end lifecycle, command, event, routing and moderation tests for `sunrise-chat`.

use std::fmt::Display;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use sunrise_chat::{
    ADMIN_PERMISSION, Channel, ChatConfig, ChatService, PLUGIN_NAME, STAFF_PERMISSION,
    SunriseChatPlugin, record_audit,
};
use sunrise_plugin_sdk::actor::{CommandActor, VecMessageSink};
use sunrise_plugin_sdk::admin_panel::PanelWidget;
use sunrise_plugin_sdk::component::Component;
use sunrise_plugin_sdk::config::ConfigStore;
use sunrise_plugin_sdk::event::{Cancellable, dispatch_event};
use sunrise_plugin_sdk::events::player::AsyncChatEvent;
use sunrise_plugin_sdk::identity::{PlayerId, PlayerRef, WorldId};
use sunrise_plugin_sdk::live_host::LiveServerHost;
use sunrise_plugin_sdk::manager::{PluginManager, PluginState};
use sunrise_plugin_sdk::ops::{AuditRecord, AuditSink};
use sunrise_plugin_sdk::permission::{MapPermissionProvider, Tristate};
use sunrise_plugin_sdk::player::MockPlayer;
use sunrise_plugin_sdk::plugin::CommandResult;
use sunrise_plugin_sdk::prelude::{SdkError, SdkResult};
use sunrise_plugin_sdk::server::Server;
use sunrise_plugin_sdk::spatial::Location;
use sunrise_plugin_sdk::world::MockWorld;

fn ok<T, E: Display>(result: Result<T, E>) -> T {
    match result {
        Ok(value) => value,
        Err(err) => panic!("unexpected error: {err}"),
    }
}

fn world_id() -> WorldId {
    ok(WorldId::new("overworld"))
}

fn player_id(id: u8) -> PlayerId {
    PlayerId::new(u128::from(id))
}

fn setup_with(
    config: ChatConfig,
    now: Arc<AtomicU64>,
    permissions: Option<MapPermissionProvider>,
) -> SdkResult<(LiveServerHost, PluginManager, Arc<ChatService>)> {
    let clock_now = Arc::clone(&now);
    let clock: Arc<dyn Fn() -> u64 + Send + Sync> =
        Arc::new(move || clock_now.load(Ordering::SeqCst));
    let service = Arc::new(ChatService::with_clock(config, clock));
    let mut host = LiveServerHost::new();
    host.server_mut().add_world(MockWorld::new(world_id()));
    if let Some(provider) = permissions {
        host.server_mut()
            .set_permission_provider(Box::new(provider));
    }
    let mut manager = PluginManager::new();
    manager.register(Box::new(SunriseChatPlugin::with_service(Arc::clone(
        &service,
    ))))?;
    manager.enable_plugin(PLUGIN_NAME, &mut host)?;
    Ok((host, manager, service))
}

fn setup_quota_free() -> SdkResult<(LiveServerHost, PluginManager, Arc<ChatService>)> {
    setup_with(
        ChatConfig {
            cooldown_ms: 0,
            duplicate_window_ms: 0,
            ..ChatConfig::default()
        },
        Arc::new(AtomicU64::new(50_000)),
        None,
    )
}

fn add_player(host: &mut LiveServerHost, id: u8, name: &str, x: f64, z: f64) {
    host.server_mut().add_player(MockPlayer::new(
        player_id(id),
        name,
        Location::at(world_id(), x, 64.0, z),
    ));
}

fn add_player_in(host: &mut LiveServerHost, id: u8, name: &str, world: &str, x: f64, z: f64) {
    let world = ok(WorldId::new(world));
    host.server_mut().add_player(MockPlayer::new(
        player_id(id),
        name,
        Location::at(world, x, 64.0, z),
    ));
}

fn actor(id: u8, name: &str) -> CommandActor {
    CommandActor::player(PlayerRef::new(player_id(id), name), None)
}

fn run_command(
    host: &mut LiveServerHost,
    actor: &CommandActor,
    line: &str,
) -> (SdkResult<CommandResult>, Vec<String>) {
    let mut sink = VecMessageSink::new();
    let dispatcher = std::mem::take(host.commands_mut());
    let result = dispatcher.dispatch(actor, host, line, &mut sink);
    *host.commands_mut() = dispatcher;
    (result, sink.messages().to_vec())
}

fn send_chat(host: &mut LiveServerHost, sender: u8, text: &str) -> SdkResult<AsyncChatEvent> {
    let mut event = AsyncChatEvent {
        player: player_id(sender),
        message: Component::text(text),
        original_message: Component::text(text),
        viewers: host.server().online_player_ids(),
        renderer: None,
        cancelled: false,
    };
    dispatch_event(host, &mut event)?;
    Ok(event)
}

fn plain_messages(host: &LiveServerHost, id: u8) -> Vec<String> {
    host.server()
        .mock_player(player_id(id))
        .map(|player| {
            player
                .sent_components()
                .iter()
                .map(Component::to_plain_text)
                .collect()
        })
        .unwrap_or_default()
}

fn has_message(host: &LiveServerHost, id: u8, needle: &str) -> bool {
    plain_messages(host, id)
        .iter()
        .any(|line| line.contains(needle))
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
fn enable_registers_service_and_disable_cleans_up() -> SdkResult<()> {
    let (mut host, mut manager, _service) = setup_quota_free()?;
    assert_eq!(manager.state(PLUGIN_NAME), Some(&PluginState::Enabled));
    assert!(host.services().contains::<ChatService>());
    assert!(host.server().config().exists("sunrise-chat/chat.toml"));
    manager.disable_plugin(PLUGIN_NAME, &mut host)?;
    assert_eq!(manager.state(PLUGIN_NAME), Some(&PluginState::Disabled));
    assert!(!host.services().contains::<ChatService>());
    Ok(())
}

#[test]
fn channel_routing_and_active_switch() -> SdkResult<()> {
    let mut permissions = MapPermissionProvider::new();
    permissions.set(player_id(1), STAFF_PERMISSION, Tristate::True);
    permissions.set(player_id(1), ADMIN_PERMISSION, Tristate::True);
    let now = Arc::new(AtomicU64::new(60_000));
    let (mut host, _manager, service) = setup_with(
        ChatConfig {
            local_radius_blocks: 100.0,
            cooldown_ms: 0,
            duplicate_window_ms: 0,
            ..ChatConfig::default()
        },
        now,
        Some(permissions),
    )?;
    add_player(&mut host, 1, "Alice", 0.0, 0.0);
    add_player(&mut host, 2, "Bob", 10.0, 0.0);
    add_player(&mut host, 3, "Charlie", 500.0, 0.0);

    let alice = actor(1, "Alice");
    let bob = actor(2, "Bob");

    let (result, messages) = run_command(&mut host, &alice, "/ch local");
    assert!(matches!(result, Ok(CommandResult::Ok(_))));
    assert!(
        messages
            .iter()
            .any(|line| line.contains("Active channel set to local"))
    );
    assert_eq!(service.active_channel(player_id(1)), Channel::Local);

    let event = send_chat(&mut host, 1, "hello @Bob")?;
    assert!(event.is_cancelled());
    assert!(has_message(&host, 1, "[L] Alice: hello @Bob [local]"));
    assert!(has_message(&host, 2, "[L] Alice: hello @Bob [local]"));
    assert!(!has_message(&host, 3, "[L] Alice:"));

    let (result, _) = run_command(&mut host, &alice, "/g global hello");
    assert!(matches!(result, Ok(CommandResult::Ok(_))));
    for id in [1, 2, 3] {
        assert!(has_message(&host, id, "[G] Alice: global hello [global]"));
    }

    let (result, _) = run_command(&mut host, &alice, "/sc staff only");
    assert!(matches!(result, Ok(CommandResult::Ok(_))));
    assert!(has_message(&host, 1, "[SC] Alice: staff only [staff]"));
    assert!(!has_message(&host, 2, "staff only"));
    assert!(!has_message(&host, 3, "staff only"));

    let (result, messages) = run_command(&mut host, &bob, "/ch staff");
    assert!(matches!(result, Ok(CommandResult::Error(_))));
    assert!(messages.iter().any(|line| line.contains("permission")));
    let (result, messages) = run_command(&mut host, &bob, "/sc denied");
    assert!(matches!(result, Err(SdkError::PermissionDenied { .. })));
    assert!(messages.iter().any(|line| line.contains("permission")));
    assert!(!has_message(&host, 1, "denied"));

    let (result, messages) = run_command(&mut host, &alice, "/ch nonsense");
    assert!(matches!(result, Ok(CommandResult::Usage(_))));
    assert!(
        messages
            .iter()
            .any(|line| line.contains("/ch <channel:word>"))
    );
    Ok(())
}

#[test]
fn local_radius_filters_distance_and_world() -> SdkResult<()> {
    let now = Arc::new(AtomicU64::new(70_000));
    let (mut host, _manager, _service) = setup_with(
        ChatConfig {
            local_radius_blocks: 50.0,
            cooldown_ms: 0,
            duplicate_window_ms: 0,
            ..ChatConfig::default()
        },
        now,
        None,
    )?;
    add_player(&mut host, 1, "Alice", 0.0, 0.0);
    add_player(&mut host, 2, "Bob", 30.0, 0.0);
    add_player(&mut host, 3, "Charlie", 80.0, 0.0);
    add_player_in(&mut host, 4, "Dean", "nether", 0.0, 0.0);

    let alice = actor(1, "Alice");
    let (result, _) = run_command(&mut host, &alice, "/l local ping");
    assert!(matches!(result, Ok(CommandResult::Ok(_))));
    assert!(has_message(&host, 1, "[L] Alice: local ping [local]"));
    assert!(has_message(&host, 2, "[L] Alice: local ping [local]"));
    assert!(!has_message(&host, 3, "local ping"));
    assert!(!has_message(&host, 4, "local ping"));

    let event = send_chat(&mut host, 2, "local reply")?;
    assert!(event.is_cancelled());
    assert!(has_message(&host, 1, "local reply"));
    Ok(())
}

#[test]
fn ignore_opt_out_filters_ignored_sender() -> SdkResult<()> {
    let (mut host, _manager, service) = setup_quota_free()?;
    add_player(&mut host, 1, "Alice", 0.0, 0.0);
    add_player(&mut host, 2, "Bob", 10.0, 0.0);
    add_player(&mut host, 3, "Charlie", 20.0, 0.0);

    let bob = actor(2, "Bob");
    let (result, messages) = run_command(&mut host, &bob, "/ignore Alice");
    assert!(matches!(result, Ok(CommandResult::Ok(_))));
    assert!(messages.iter().any(|line| line.contains("Ignoring Alice")));
    assert!(service.is_ignored(player_id(2), player_id(1)));

    let _ = send_chat(&mut host, 1, "secret one")?;
    assert!(has_message(&host, 1, "secret one"));
    assert!(has_message(&host, 3, "secret one"));
    assert!(!has_message(&host, 2, "secret one"));

    let (result, messages) = run_command(&mut host, &bob, "/ignore Alice");
    assert!(matches!(result, Ok(CommandResult::Ok(_))));
    assert!(
        messages
            .iter()
            .any(|line| line.contains("No longer ignoring Alice"))
    );
    let _ = send_chat(&mut host, 1, "visible two")?;
    assert!(has_message(&host, 2, "visible two"));

    let (result, messages) = run_command(&mut host, &bob, "/ignore Bob");
    assert!(matches!(result, Ok(CommandResult::Error(_))));
    assert!(
        messages
            .iter()
            .any(|line| line.contains("cannot ignore yourself"))
    );
    let (result, messages) = run_command(&mut host, &bob, "/ignore Ghost");
    assert!(matches!(result, Ok(CommandResult::Error(_))));
    assert!(messages.iter().any(|line| line.contains("not found")));
    Ok(())
}

#[test]
fn anti_spam_cooldown_duplicate_and_slowmode() -> SdkResult<()> {
    let now = Arc::new(AtomicU64::new(100_000));
    let (mut host, _manager, service) = setup_with(
        ChatConfig {
            cooldown_ms: 1_000,
            duplicate_window_ms: 5_000,
            ..ChatConfig::default()
        },
        Arc::clone(&now),
        None,
    )?;
    add_player(&mut host, 1, "Alice", 0.0, 0.0);
    add_player(&mut host, 2, "Bob", 10.0, 0.0);

    let _ = send_chat(&mut host, 1, "first")?;
    assert!(has_message(&host, 2, "first"));
    let _ = send_chat(&mut host, 1, "second")?;
    assert!(has_message(&host, 1, "Slow down"));
    assert!(!has_message(&host, 2, "second"));

    now.store(102_000, Ordering::SeqCst);
    let _ = send_chat(&mut host, 1, "first")?;
    assert!(has_message(&host, 1, "Duplicate message blocked"));
    assert_eq!(
        service.status().channel_counts.get(&Channel::Global),
        Some(&1)
    );

    now.store(108_000, Ordering::SeqCst);
    let _ = send_chat(&mut host, 1, "first")?;
    assert_eq!(
        service.status().channel_counts.get(&Channel::Global),
        Some(&2)
    );

    let console = CommandActor::console();
    let (result, messages) = run_command(&mut host, &console, "/chat slowmode 5");
    assert!(matches!(result, Ok(CommandResult::Ok(_))));
    assert!(
        messages
            .iter()
            .any(|line| line.contains("Slowmode set to 5s"))
    );

    now.store(109_000, Ordering::SeqCst);
    let _ = send_chat(&mut host, 1, "slow")?;
    assert!(has_message(&host, 1, "Slowmode active"));
    assert!(!has_message(&host, 2, "slow"));

    now.store(114_000, Ordering::SeqCst);
    let _ = send_chat(&mut host, 1, "slow")?;
    assert!(has_message(&host, 2, "slow"));
    assert_eq!(service.status().slowmode_seconds, 5);
    assert!(service.status().rejected_total >= 3);
    Ok(())
}

#[test]
fn moderation_commands_panel_and_audit_sink() -> SdkResult<()> {
    let mut permissions = MapPermissionProvider::new();
    permissions.set(player_id(1), ADMIN_PERMISSION, Tristate::True);
    let now = Arc::new(AtomicU64::new(120_000));
    let (mut host, _manager, service) = setup_with(
        ChatConfig {
            cooldown_ms: 0,
            duplicate_window_ms: 0,
            ..ChatConfig::default()
        },
        Arc::clone(&now),
        Some(permissions),
    )?;
    add_player(&mut host, 1, "Alice", 0.0, 0.0);
    add_player(&mut host, 2, "Bob", 10.0, 0.0);

    let alice = actor(1, "Alice");
    let bob = actor(2, "Bob");

    let (result, messages) = run_command(&mut host, &bob, "/chat slowmode 5");
    assert!(matches!(result, Err(SdkError::PermissionDenied { .. })));
    assert!(messages.iter().any(|line| line.contains("permission")));

    let (result, messages) = run_command(&mut host, &alice, "/chat slowmode 5");
    assert!(matches!(result, Ok(CommandResult::Ok(_))));
    assert!(
        messages
            .iter()
            .any(|line| line.contains("Slowmode set to 5s"))
    );

    let (result, messages) = run_command(&mut host, &alice, "/chat mute");
    assert!(matches!(result, Ok(CommandResult::Ok(_))));
    assert!(
        messages
            .iter()
            .any(|line| line.contains("Chat is now muted"))
    );

    let _ = send_chat(&mut host, 2, "blocked by mute")?;
    assert!(has_message(&host, 2, "muted"));
    assert!(!has_message(&host, 1, "blocked by mute"));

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
    assert_eq!(metric("slowmode_seconds"), Some(5.0));
    assert_eq!(metric("muted"), Some(1.0));
    assert_eq!(metric("rejected_total"), Some(1.0));
    let has_log = panel.widgets.iter().any(|widget| match widget {
        PanelWidget::Log { lines } => {
            lines
                .iter()
                .any(|line| line.contains("slowmode set to 5s by Alice"))
                && lines
                    .iter()
                    .any(|line| line.contains("chat muted by Alice"))
        }
        _ => false,
    });
    assert!(has_log, "panel log should expose moderation actions");

    let record = service.set_slowmode(9, "Alice");
    let mut sink = FakeAuditSink {
        records: Vec::new(),
    };
    record_audit(Some(&mut sink), &record)?;
    assert_eq!(sink.records.len(), 1);
    assert_eq!(sink.records[0].action, "slowmode");
    assert_eq!(sink.records[0].detail.as_deref(), Some("seconds=9"));

    let (result, messages) = run_command(&mut host, &alice, "/chat mute");
    assert!(matches!(result, Ok(CommandResult::Ok(_))));
    assert!(
        messages
            .iter()
            .any(|line| line.contains("Chat is now unmuted"))
    );

    let (result, _) = run_command(&mut host, &alice, "/chat slowmode 0");
    assert!(matches!(result, Ok(CommandResult::Ok(_))));
    assert_eq!(service.status().slowmode_seconds, 0);

    let (result, _) = run_command(&mut host, &alice, "/chat unknown");
    assert!(matches!(result, Err(SdkError::InvalidArgument(_))));
    let (result, messages) = run_command(&mut host, &alice, "/chat");
    assert!(matches!(result, Ok(CommandResult::Usage(_))));
    assert!(
        messages
            .iter()
            .any(|line| line.contains("/chat <subcommand:choice>"))
    );
    Ok(())
}
