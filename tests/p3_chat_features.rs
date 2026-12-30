use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;

use sunrise_chat::{
    ADMIN_PERMISSION, ChatConfig, ChatService, PLUGIN_NAME, SPY_PERMISSION, SunriseChatPlugin,
};
use sunrise_plugin_sdk::actor::{CommandActor, VecMessageSink};
use sunrise_plugin_sdk::component::Component;
use sunrise_plugin_sdk::error::SdkResult;
use sunrise_plugin_sdk::event::dispatch_event;
use sunrise_plugin_sdk::events::player::AsyncChatEvent;
use sunrise_plugin_sdk::identity::{PlayerId, PlayerRef, WorldId};
use sunrise_plugin_sdk::live_host::LiveServerHost;
use sunrise_plugin_sdk::manager::PluginManager;
use sunrise_plugin_sdk::permission::{MapPermissionProvider, Tristate};
use sunrise_plugin_sdk::player::MockPlayer;
use sunrise_plugin_sdk::plugin::CommandResult;
use sunrise_plugin_sdk::server::Server;
use sunrise_plugin_sdk::spatial::Location;
use sunrise_plugin_sdk::world::MockWorld;
use sunrise_plugin_sdk::world_services::PlaceholderResolver;

fn temp_root(label: &str) -> PathBuf {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_nanos())
        .unwrap_or_default();
    std::env::temp_dir().join(format!(
        "sunrise-chat-{label}-{}-{nanos}",
        std::process::id()
    ))
}

fn pid(byte: u8) -> PlayerId {
    PlayerId::new(u128::from(byte))
}

fn actor(id: u8, name: &str) -> CommandActor {
    CommandActor::player(PlayerRef::new(pid(id), name), None)
}

fn add_player(host: &mut LiveServerHost, id: u8, name: &str) -> SdkResult<()> {
    let world = WorldId::new("overworld")?;
    host.server_mut().add_player(MockPlayer::new(
        pid(id),
        name,
        Location::at(world, 0.0, 64.0, 0.0),
    ));
    Ok(())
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

fn plain_messages(host: &LiveServerHost, id: u8) -> Vec<String> {
    host.server()
        .mock_player(pid(id))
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

struct PapiDouble;

impl PlaceholderResolver for PapiDouble {
    fn resolve(&self, _player: Option<PlayerId>, input: &str) -> String {
        input
            .replace("%player_name%", "AlicePAPI")
            .replace("%custom%", "X")
    }
}

fn quota_free_config() -> ChatConfig {
    ChatConfig {
        cooldown_ms: 0,
        duplicate_window_ms: 0,
        ..ChatConfig::default()
    }
}

#[test]
fn runtime_mute_ignore_and_spy_survive_restart() -> SdkResult<()> {
    let root = temp_root("persist");
    let mut host = LiveServerHost::new();
    host.server_mut()
        .add_world(MockWorld::new(WorldId::new("overworld")?));
    host.server_mut().set_data_dir(&root);
    add_player(&mut host, 1, "Alice")?;
    add_player(&mut host, 2, "Bob")?;
    add_player(&mut host, 3, "Charlie")?;
    let mut perms = MapPermissionProvider::new();
    perms.set(pid(3), SPY_PERMISSION, Tristate::True);
    host.server_mut().set_permission_provider(Box::new(perms));

    let service = Arc::new(ChatService::new(quota_free_config()));
    let mut manager = PluginManager::new();
    manager.register(Box::new(SunriseChatPlugin::with_service(Arc::clone(
        &service,
    ))))?;
    manager.enable_plugin(PLUGIN_NAME, &mut host)?;

    let alice = actor(1, "Alice");
    let (result, _) = run_command(&mut host, &alice, "/ignore Bob");
    assert!(matches!(result, Ok(CommandResult::Ok(_))), "{result:?}");
    let (result, _) = run_command(&mut host, &CommandActor::console(), "/chat mute Bob");
    assert!(matches!(result, Ok(CommandResult::Ok(_))), "{result:?}");
    let charlie = actor(3, "Charlie");
    let (result, messages) = run_command(&mut host, &charlie, "/spy");
    assert!(matches!(result, Ok(CommandResult::Ok(_))), "{result:?}");
    assert!(
        messages
            .iter()
            .any(|line| line.contains("Social spy enabled"))
    );

    assert!(service.is_ignored(pid(1), pid(2)));
    assert!(service.is_player_muted(pid(2)));
    assert!(service.is_spy(pid(3)));

    // Simulate an abrupt restart: a new plugin instance reads the on-disk state file.
    let service2 = Arc::new(ChatService::new(quota_free_config()));
    let mut manager2 = PluginManager::new();
    manager2.register(Box::new(SunriseChatPlugin::with_service(Arc::clone(
        &service2,
    ))))?;
    let mut host2 = LiveServerHost::new();
    host2
        .server_mut()
        .add_world(MockWorld::new(WorldId::new("overworld")?));
    host2.server_mut().set_data_dir(&root);
    add_player(&mut host2, 1, "Alice")?;
    add_player(&mut host2, 2, "Bob")?;
    add_player(&mut host2, 3, "Charlie")?;
    manager2.enable_plugin(PLUGIN_NAME, &mut host2)?;

    assert!(service2.is_ignored(pid(1), pid(2)));
    assert!(service2.is_player_muted(pid(2)));
    assert!(service2.is_spy(pid(3)));

    let _ = std::fs::remove_dir_all(&root);
    Ok(())
}

#[test]
fn configured_formats_placeholders_private_messages_reply_and_spy() -> SdkResult<()> {
    let mut formats = BTreeMap::new();
    formats.insert(
        "global".to_owned(),
        "&6[%channel%] %player_name%: %message%".to_owned(),
    );
    formats.insert(
        "msg".to_owned(),
        "[PM] %sender% -> %target%: %message%".to_owned(),
    );
    formats.insert(
        "spy".to_owned(),
        "[SPY] %sender% -> %target%: %message%".to_owned(),
    );
    let config = ChatConfig {
        cooldown_ms: 0,
        duplicate_window_ms: 0,
        formats,
        ..ChatConfig::default()
    };

    let mut host = LiveServerHost::new();
    host.server_mut()
        .add_world(MockWorld::new(WorldId::new("overworld")?));
    add_player(&mut host, 1, "Alice")?;
    add_player(&mut host, 2, "Bob")?;
    add_player(&mut host, 3, "Charlie")?;
    let mut perms = MapPermissionProvider::new();
    perms.set(pid(3), SPY_PERMISSION, Tristate::True);
    perms.set(pid(1), ADMIN_PERMISSION, Tristate::True);
    host.server_mut().set_permission_provider(Box::new(perms));
    let owner = host.service_owner("chat-tests");
    let resolver: Arc<dyn PlaceholderResolver> = Arc::new(PapiDouble);
    host.services_mut().register(owner, Arc::new(resolver))?;

    let service = Arc::new(ChatService::new(config));
    let mut manager = PluginManager::new();
    manager.register(Box::new(SunriseChatPlugin::with_service(Arc::clone(
        &service,
    ))))?;
    manager.enable_plugin(PLUGIN_NAME, &mut host)?;

    let mut chat = AsyncChatEvent {
        player: pid(1),
        message: Component::text("hi %custom%"),
        original_message: Component::text("hi %custom%"),
        viewers: host.server().online_player_ids(),
        renderer: None,
        cancelled: false,
    };
    dispatch_event(&mut host, &mut chat)?;
    assert!(chat.cancelled);
    assert!(
        has_message(&host, 2, "[global] AlicePAPI: hi X"),
        "{:?}",
        plain_messages(&host, 2)
    );

    let charlie = actor(3, "Charlie");
    let (result, _) = run_command(&mut host, &charlie, "/spy");
    assert!(matches!(result, Ok(CommandResult::Ok(_))));

    let alice = actor(1, "Alice");
    let (result, _) = run_command(&mut host, &alice, "/msg Bob hello %custom%");
    assert!(matches!(result, Ok(CommandResult::Ok(None))), "{result:?}");
    assert!(has_message(&host, 2, "[PM] Alice -> Bob: hello X"));
    assert!(has_message(&host, 1, "[PM] Alice -> Bob: hello X"));
    assert!(has_message(&host, 3, "[SPY] Alice -> Bob: hello X"));

    let bob = actor(2, "Bob");
    let (result, _) = run_command(&mut host, &bob, "/reply from bob");
    assert!(matches!(result, Ok(CommandResult::Ok(None))), "{result:?}");
    assert!(has_message(&host, 1, "[PM] Bob -> Alice: from bob"));
    assert!(has_message(&host, 3, "[SPY] Bob -> Alice: from bob"));

    let (result, _) = run_command(&mut host, &bob, "/ignore Alice");
    assert!(matches!(result, Ok(CommandResult::Ok(_))));
    let (result, messages) = run_command(&mut host, &alice, "/msg Bob secret");
    assert!(matches!(result, Ok(CommandResult::Error(_))), "{result:?}");
    assert!(messages.iter().any(|line| line.contains("ignoring")));
    assert!(!has_message(&host, 2, "secret"));

    Ok(())
}
