//! The chat server's channels as the world keeps them: the channels the
//! character is on and the link's logins. [`Channels`] owns them.
use super::ChannelLine;
use eq_network_game::chat_server::{ChannelEvent, ChannelLink};

/// What the world keeps of the chat server.
#[derive(Default)]
pub(super) struct Channels {
    /// The chat server channels the character is on, in slot order, as the
    /// chat server's last list named them; kept across zones until the link
    /// ends or the character leaves the world.
    joined: Vec<String>,
    /// How many times a link has taken the login, so the autojoin goes once
    /// for each (read R49-12 c, checklist 6.616).
    logins: u64,
    /// Whether a link has taken the login and not ended since.
    up: bool,
}

impl Channels {
    /// The channels the character is on, in slot order.
    pub(super) fn joined(&self) -> &[String] {
        &self.joined
    }

    /// How many times a link has taken the login.
    pub(super) const fn logins(&self) -> u64 {
        self.logins
    }

    /// Whether a link has taken the login and not ended since.
    pub(super) const fn up(&self) -> bool {
        self.up
    }

    /// The link ended, by its own loss, a camp or the session's end: no
    /// channel is joined until the next one's list.
    pub(super) fn ended(&mut self) {
        self.joined.clear();
        self.up = false;
    }

    /// Follows the link as the session tells it, and returns the line a
    /// lost link prints.
    pub(super) fn link(&mut self, link: ChannelLink) -> Option<ChannelLine> {
        match link {
            ChannelLink::Up => {
                self.logins = self.logins.wrapping_add(1);
                self.up = true;
                None
            }
            ChannelLink::Lost { .. } => {
                self.ended();
                Some(ChannelLine::Lost)
            }
        }
    }

    /// Keeps the chat server's list of joined channels, and returns the
    /// rest as lines. The server's text is untrusted: its item links are
    /// read as any chat's, and it prints through the ordinary chat path.
    pub(super) fn apply(&mut self, event: &ChannelEvent) -> Option<ChannelLine> {
        Some(match event {
            ChannelEvent::Joined { channels } => {
                self.joined.clone_from(channels);
                return None;
            }
            ChannelEvent::Message {
                channel,
                sender,
                text,
            } => ChannelLine::Message {
                slot: self
                    .joined
                    .iter()
                    .position(|joined| joined.eq_ignore_ascii_case(channel))
                    .map(|index| index + 1),
                channel: plain(channel),
                sender: plain(sender),
                text: eq_network_game::chat::message(text.as_bytes(), false).into(),
            },
            ChannelEvent::Notice { text } => {
                ChannelLine::Notice(eq_network_game::chat::message(text.as_bytes(), false).into())
            }
            ChannelEvent::MemberJoined { channel, name } => ChannelLine::Member {
                channel: plain(channel),
                name: plain(name),
                joined: true,
            },
            ChannelEvent::MemberLeft { channel, name } => ChannelLine::Member {
                channel: plain(channel),
                name: plain(name),
                joined: false,
            },
        })
    }
}

/// A name the chat server sent, a channel's or a player's, as plain text:
/// without control characters, the item link marker among them, so that it
/// prints as words and can start no link.
fn plain(name: &str) -> String {
    name.chars().filter(|c| !c.is_control()).collect()
}
