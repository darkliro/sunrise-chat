# Changelog

## 0.1.0

- Initial release of `sunrise-chat`.
- Channels: `global`, `local` with configurable radius, and permission-gated `staff`.
- Per-player active channel switching with `/ch <channel:word>`, `/g <message:string>`,
  `/l <message:string>` and `/sc <message:string>`.
- Recipient-scoped delivery through SDK 8.2 `ChatDeliveryHost` with offline-host fallback.
- Rich `Component` formatting with prefixes/suffixes, hover/click metadata and `@player`
  mention highlighting.
- Per-viewer `/ignore <player:word>` opt-out.
- Anti-spam with per-player cooldown, duplicate-message guard and slowmode.
- Moderation commands `/chat slowmode <seconds:int>` and `/chat mute`, `AuditSink` records,
  and an admin-console `PanelDescriptor`.
- Configuration persisted through `ConfigStore` (`chat.toml`).
