# sunrise-chat

Channel-based SMP chat for [Sunrise](https://playsunrise.net/docs/modding) servers with rich
`Component` formatting, mentions, ignore, anti-spam and moderation hooks. Built for the Sunrise
plugin SDK 8.2.0.

## Clean-room provenance

This is a clean-room Rust implementation with zero upstream Java code. Nothing is copied,
translated, linked, or vendored from any Java plugin; the crate is written from scratch against
the Sunrise SDK.

## What it does

- Per-player active channel switching between `global`, `local` and permission-gated `staff`.
- Local chat filtered by world and a configurable block radius (`local_radius_blocks`).
- Recipient-scoped delivery through the SDK 8.2 `ChatDeliveryHost`; hosts without the capability
  fall back to per-recipient `Player::send_component`.
- Rich `Component` formatting with channel prefixes and suffixes, sender and channel hover/click
  metadata, and highlighted `@player` mentions (case-insensitive against online players).
- Per-viewer `/ignore` opt-out: ignored senders are filtered out of that viewer's recipients.
- Anti-spam: per-player cooldown, duplicate-message guard and admin-configurable slowmode.
- Moderation: `/chat slowmode <seconds:int>`, `/chat mute`, player mutes via the exported service,
  `AuditSink` records for moderation changes and a `PanelDescriptor` exposing channel stats,
  slowmode state, mute state and recent moderation actions.
- Configurable per-channel `formats` templates with intrinsic tokens (`%player%`, `%message%`, `%channel%`, `%prefix%`, `%suffix%`) and live PAPI placeholders from `PlaceholderResolver`.
- Private messages `/msg` (aliases `/tell`, `/whisper`), `/reply`, and permission-gated social spy `/spy`.
- Persistent runtime state (`state.toml`): player mutes, ignore relations and social-spy viewers survive restarts through atomic temp+fsync+rename writes.
- Configuration persisted through `ConfigStore` (`chat.toml`).
- `#![forbid(unsafe_code)]`.

## Commands

All command usages use `<name:kind>` / `[name:kind]`.

| Command | Permission | Description |
| --- | --- | --- |
| `/ch <channel:word>` | — | Switch your active chat channel (`global`, `local`, `staff`). Staff requires `sunrise.chat.staff`. |
| `/g <message:string>` | — | Send to the global channel. |
| `/l <message:string>` | — | Send to the local channel (same world within radius). |
| `/sc <message:string>` | `sunrise.chat.staff` | Send to the staff channel. |
| `/ignore <player:word>` | — | Toggle ignoring another player's messages. |
| `/chat slowmode <seconds:int>` | `sunrise.chat.admin` | Set slowmode seconds between messages (`0` disables, max 3600). |
| `/chat mute` | `sunrise.chat.admin` | Toggle global chat mute. |

## Configuration

`chat.toml` is created with defaults on first enable:

```toml
local_radius_blocks = 128.0
cooldown_ms = 1000
duplicate_window_ms = 5000
slowmode_seconds = 0
max_message_length = 256
muted = false
```

Slowmode and mute changes are persisted back to `chat.toml`.

## Sunrise plugin SDK

| Item | Value |
| --- | --- |
| Plugin struct | `SunriseChatPlugin` |
| Manifest name | `sunrise-chat` |
| API version | `ApiVersion::new(8, 0)` |
| Registered service | `Arc<ChatService>` |
| Host hooks | `AsyncChatEvent` cancellable handler, commands, panel descriptor |
| Permissions | `sunrise.chat.staff`, `sunrise.chat.admin` |
| Soft dependencies | none |

`ChatService` is exported through `ServiceRegistry` and exposes channel selection, ignore
management, message submission, moderation toggles, status and `panel_descriptor`.

## Tests and verification

```bash
cargo fmt --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked --all-targets
sunrise-plugin check .
sunrise-plugin pack . sunrise-chat-v0.1.0.smod --release --locked
```

Unit tests cover config normalization, channel parsing, mention highlighting, rich formatting,
delivery construction, anti-spam rules, ignore toggles, moderation audit records and panel
descriptors. Integration tests boot the plugin in `LiveServerHost`, cover channel routing and
active switching, local radius and world filtering, ignore opt-out, cooldown/duplicate/slowmode
rejection, muted delivery, permission gates, panel widgets and lifecycle cleanup.

## License

[PolyForm Shield License 1.0.0](https://polyformproject.org/licenses/shield/1.0.0/), as
declared in `Cargo.toml` and `sunrise-mod.toml`.
