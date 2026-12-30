//! Channel definitions, anti-spam outcomes and rich `Component` chat formatting.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use sunrise_plugin_sdk::chat::{ChatChannel, ChatDelivery};
use sunrise_plugin_sdk::component::{ClickEvent, Component, NamedColor, TextColor};
use sunrise_plugin_sdk::identity::PlayerId;

#[derive(
    Copy, Clone, Debug, Default, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize,
)]
#[serde(rename_all = "snake_case")]
pub enum Channel {
    #[default]
    Global,
    Local,
    Staff,
}

impl Channel {
    #[must_use]
    pub fn parse(token: &str) -> Option<Self> {
        match token.trim().to_ascii_lowercase().as_str() {
            "global" | "g" => Some(Self::Global),
            "local" | "l" => Some(Self::Local),
            "staff" | "sc" => Some(Self::Staff),
            _ => None,
        }
    }

    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Global => "global",
            Self::Local => "local",
            Self::Staff => "staff",
        }
    }

    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Global => "Global",
            Self::Local => "Local",
            Self::Staff => "Staff",
        }
    }

    #[must_use]
    pub const fn prefix(self) -> &'static str {
        match self {
            Self::Global => "[G]",
            Self::Local => "[L]",
            Self::Staff => "[SC]",
        }
    }

    #[must_use]
    pub const fn suffix(self) -> &'static str {
        match self {
            Self::Global => "[global]",
            Self::Local => "[local]",
            Self::Staff => "[staff]",
        }
    }

    #[must_use]
    pub const fn prefix_color(self) -> NamedColor {
        match self {
            Self::Global => NamedColor::Gold,
            Self::Local => NamedColor::Green,
            Self::Staff => NamedColor::Aqua,
        }
    }

    #[must_use]
    pub const fn name_color(self) -> NamedColor {
        match self {
            Self::Global => NamedColor::Yellow,
            Self::Local => NamedColor::White,
            Self::Staff => NamedColor::LightPurple,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RejectReason {
    Empty,
    TooLong { max: usize },
    Muted,
    Duplicate,
    Slowmode { wait_ms: u64 },
    Cooldown { wait_ms: u64 },
    ChannelDenied,
}

impl RejectReason {
    #[must_use]
    pub fn feedback(&self) -> String {
        match self {
            Self::Empty => "Message cannot be empty.".to_owned(),
            Self::TooLong { max } => {
                format!("Message exceeds the maximum length of {max} characters.")
            }
            Self::Muted => "Chat is currently muted.".to_owned(),
            Self::Duplicate => "Duplicate message blocked.".to_owned(),
            Self::Slowmode { wait_ms } => format!(
                "Slowmode active: wait {}s before chatting.",
                wait_ms.div_ceil(1_000).max(1)
            ),
            Self::Cooldown { wait_ms } => format!(
                "Slow down: wait {:.1}s before chatting.",
                *wait_ms as f64 / 1_000.0
            ),
            Self::ChannelDenied => {
                "You do not have permission to use the staff channel.".to_owned()
            }
        }
    }
}

fn push_token(token: &mut String, names: &BTreeMap<String, String>, out: &mut Vec<Component>) {
    let raw = std::mem::take(token);
    let trimmed = raw.trim_end_matches(['.', ',', '!', '?', ':', ';']);
    let punctuation = &raw[trimmed.len()..];
    if let Some(name_part) = trimmed.strip_prefix('@')
        && !name_part.is_empty()
        && let Some(canonical) = names.get(&name_part.to_ascii_lowercase())
    {
        out.push(
            Component::text(format!("@{canonical}"))
                .color(TextColor::Named(NamedColor::Aqua))
                .bold(true)
                .hover_text(Component::text(format!("Mentioned player: {canonical}")))
                .click_event(ClickEvent::SuggestCommand(format!("/msg {canonical} "))),
        );
        if !punctuation.is_empty() {
            out.push(Component::text(punctuation.to_owned()));
        }
        return;
    }
    out.push(Component::text(raw));
}

/// Splits a message into plain and highlighted `@player` mention components.
#[must_use]
pub fn highlight_mentions(message: &str, online_names: &[String]) -> Vec<Component> {
    let names: BTreeMap<String, String> = online_names
        .iter()
        .map(|name| (name.to_ascii_lowercase(), name.clone()))
        .collect();
    let mut out = Vec::new();
    let mut plain = String::new();
    let mut token = String::new();
    for ch in message.chars() {
        if ch.is_whitespace() {
            if !token.is_empty() {
                push_token(&mut token, &names, &mut out);
            }
            plain.push(ch);
        } else {
            if !plain.is_empty() {
                out.push(Component::text(std::mem::take(&mut plain)));
            }
            token.push(ch);
        }
    }
    if !token.is_empty() {
        push_token(&mut token, &names, &mut out);
    }
    if !plain.is_empty() {
        out.push(Component::text(plain));
    }
    out
}

/// Renders a rich chat line with prefix, sender metadata, mentions and suffix.
#[must_use]
pub fn format_chat_message(
    channel: Channel,
    sender_name: &str,
    message: &str,
    online_names: &[String],
) -> Component {
    let prefix = Component::text(format!("{} ", channel.prefix()))
        .color(TextColor::Named(channel.prefix_color()))
        .bold(true)
        .hover_text(Component::text(format!("{} chat channel", channel.label())))
        .click_event(ClickEvent::RunCommand(format!("/ch {}", channel.as_str())));
    let sender = Component::text(sender_name)
        .color(TextColor::Named(channel.name_color()))
        .bold(true)
        .hover_text(Component::text(format!(
            "{sender_name} in {} channel",
            channel.label()
        )))
        .click_event(ClickEvent::SuggestCommand(format!("/msg {sender_name} ")));
    let suffix = Component::text(format!(" {}", channel.suffix()))
        .color(TextColor::Named(NamedColor::DarkGray))
        .hover_text(Component::text(format!(
            "{} channel - click to switch",
            channel.label()
        )))
        .click_event(ClickEvent::RunCommand(format!("/ch {}", channel.as_str())));

    let mut line = prefix.append(sender).append(Component::text(": "));
    for part in highlight_mentions(message, online_names) {
        line = line.append(part);
    }
    line.append(suffix)
}

/// Renders a configured chat template with intrinsic tokens and highlighted mentions.
///
/// External placeholders are resolved by the caller before invoking this function.
#[must_use]
pub fn format_with_template(
    template: &str,
    channel: Channel,
    sender_name: &str,
    message: &str,
    online_names: &[String],
) -> Component {
    let mut line = Component::text("");
    let parts: Vec<&str> = template.split("%message%").collect();
    for (index, part) in parts.iter().enumerate() {
        if index > 0 {
            for mention in highlight_mentions(message, online_names) {
                line = line.append(mention);
            }
        }
        let replaced = part
            .replace("%player%", sender_name)
            .replace("%sender%", sender_name)
            .replace("%channel%", channel.as_str())
            .replace("%prefix%", channel.prefix())
            .replace("%suffix%", channel.suffix())
            .replace("%channel_prefix%", channel.prefix())
            .replace("%channel_suffix%", channel.suffix());
        if !replaced.is_empty() {
            line = line.append(Component::from_legacy(&replaced));
        }
    }
    if parts.len() == 1 && !message.is_empty() {
        for mention in highlight_mentions(message, online_names) {
            line = line.append(mention);
        }
    }
    line
}

/// Renders a direct-message template (`%sender%`, `%target%`, `%message%`).
#[must_use]
pub fn format_direct_message(
    template: &str,
    sender_name: &str,
    target_name: &str,
    message: &str,
) -> Component {
    let rendered = template
        .replace("%sender%", sender_name)
        .replace("%player%", sender_name)
        .replace("%target%", target_name)
        .replace("%receiver%", target_name)
        .replace("%message%", message);
    Component::from_legacy(&rendered)
}

/// Builds a recipient-scoped delivery for the `ChatDeliveryHost` contract.
#[must_use]
pub fn build_delivery(
    channel: Channel,
    sender: PlayerId,
    sender_name: &str,
    message: &str,
    recipients: Vec<PlayerId>,
    online_names: &[String],
) -> ChatDelivery {
    let rendered = format_chat_message(channel, sender_name, message, online_names);
    ChatDelivery::new(recipients, rendered)
        .with_channel(ChatChannel::Chat)
        .with_sender(sender)
}

#[cfg(test)]
mod tests {
    use super::*;
    use sunrise_plugin_sdk::component::ComponentContent;

    fn has_click(component: &Component, expected: &ClickEvent) -> bool {
        if component.click_event.as_ref() == Some(expected) {
            return true;
        }
        component
            .children
            .iter()
            .any(|child| has_click(child, expected))
    }

    fn find_text<'a>(component: &'a Component, needle: &str) -> Option<&'a Component> {
        if component.content.contains(needle) {
            return Some(component);
        }
        component
            .children
            .iter()
            .find_map(|child| find_text(child, needle))
    }

    #[test]
    fn channel_parsing_and_labels() {
        assert_eq!(Channel::parse("global"), Some(Channel::Global));
        assert_eq!(Channel::parse("LOCAL"), Some(Channel::Local));
        assert_eq!(Channel::parse("sc"), Some(Channel::Staff));
        assert_eq!(Channel::parse("nope"), None);
        assert_eq!(Channel::default(), Channel::Global);
        assert_eq!(Channel::Global.as_str(), "global");
        assert_eq!(Channel::Local.prefix(), "[L]");
        assert_eq!(Channel::Staff.suffix(), "[staff]");
    }

    #[test]
    fn mentions_are_highlighted_with_metadata() {
        let names = vec!["Alice".to_owned(), "Bob".to_owned()];
        let parts = highlight_mentions("hi @alice, and @nobody!", &names);
        let plain: String = parts.iter().map(Component::to_plain_text).collect();
        assert_eq!(plain, "hi @Alice, and @nobody!");
        let Some(mention) = parts.iter().find(|part| part.content == "@Alice") else {
            panic!("mention component missing");
        };
        assert_eq!(mention.color, Some(TextColor::Named(NamedColor::Aqua)));
        assert_eq!(
            mention.click_event,
            Some(ClickEvent::SuggestCommand("/msg Alice ".to_owned()))
        );
        assert!(mention.hover_event.is_some());
        assert!(matches!(mention.kind, Some(ComponentContent::Text(_))) || mention.kind.is_none());
    }

    #[test]
    fn formatted_line_contains_prefix_sender_mentions_and_suffix() {
        let names = vec!["Alice".to_owned(), "Bob".to_owned()];
        let line = format_chat_message(Channel::Local, "Alice", "hello @Bob", &names);
        assert_eq!(line.to_plain_text(), "[L] Alice: hello @Bob [local]");
        assert!(has_click(
            &line,
            &ClickEvent::RunCommand("/ch local".to_owned())
        ));
        assert!(has_click(
            &line,
            &ClickEvent::SuggestCommand("/msg Alice ".to_owned())
        ));
        assert!(has_click(
            &line,
            &ClickEvent::SuggestCommand("/msg Bob ".to_owned())
        ));
        let Some(bob) = find_text(&line, "@Bob") else {
            panic!("bob mention missing");
        };
        assert!(bob.hover_event.is_some());
    }

    #[test]
    fn delivery_carries_channel_sender_and_recipients() {
        let sender = PlayerId::new(1);
        let recipients = vec![PlayerId::new(1), PlayerId::new(2)];
        let delivery = build_delivery(
            Channel::Global,
            sender,
            "Alice",
            "hello",
            recipients.clone(),
            &["Alice".to_owned(), "Bob".to_owned()],
        );
        assert_eq!(delivery.channel, ChatChannel::Chat);
        assert_eq!(delivery.sender, Some(sender));
        assert_eq!(delivery.recipients, recipients);
        assert_eq!(
            delivery.message.to_plain_text(),
            "[G] Alice: hello [global]"
        );
    }

    #[test]
    fn reject_reason_feedback_is_readable() {
        assert!(RejectReason::Empty.feedback().contains("empty"));
        assert!(RejectReason::TooLong { max: 12 }.feedback().contains("12"));
        assert!(
            RejectReason::Slowmode { wait_ms: 2_500 }
                .feedback()
                .contains("3s")
        );
        assert!(
            RejectReason::Cooldown { wait_ms: 500 }
                .feedback()
                .contains("0.5s")
        );
        assert!(RejectReason::Duplicate.feedback().contains("Duplicate"));
        assert!(RejectReason::Muted.feedback().contains("muted"));
        assert!(
            RejectReason::ChannelDenied
                .feedback()
                .contains("permission")
        );
    }
}
