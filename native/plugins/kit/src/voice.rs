//! Telling the user who comes and goes in voice: what a voice event says
//! happened, and where.

use crate::Named;
use protoncord_phoenix_api::{Event, Events, NAMED_CHANNEL, NAMED_GUILD};

/// What somebody did in voice, with the channels' IDs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Change {
    /// Into a channel, from none or from one the host has not seen.
    Joined(u64),
    /// Out of the channel the host saw them in.
    Left(u64),
    /// From one channel to another.
    Moved(u64, u64),
}

/// What an `EVENT_VOICE_STATE` changed. `None` for a mute and the like, and
/// for a leave from where the host never saw them.
pub fn change(event: &Event<'_>) -> Option<Change> {
    let before = event.previous.and_then(|before| before.parse().ok()).unwrap_or(0);
    match (before, event.channel) {
        (before, now) if before == now => None,
        (0, now) => Some(Change::Joined(now)),
        (before, 0) => Some(Change::Left(before)),
        (before, now) => Some(Change::Moved(before, now)),
    }
}

/// A voice channel by name, as far as the host knows the names.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Place {
    /// The channel's, or a group DM's.
    pub channel: Option<String>,
    /// Its server's. None for a call.
    pub server: Option<String>,
    /// Whether it is in a server, whatever is known of that.
    pub in_server: bool,
}

impl Place {
    /// The channel, which is in the server `guild` or in none (0).
    pub fn of(events: Events, channel: u64, guild: u64) -> Self {
        let named = |kind, id| events.lookup(kind, id).ok().and_then(|json| Named::parse(&json));
        let found = named(NAMED_CHANNEL, channel);
        let guild = if guild == 0 { found.as_ref().map_or(0, |found| found.guild) } else { guild };
        let name = |named: Option<Named>| named.map(|named| named.name).filter(|name| !name.is_empty());
        Self { channel: name(found), server: if guild == 0 { None } else { name(named(NAMED_GUILD, guild)) }, in_server: guild != 0 }
    }

    /// ` in Tea Room`, or nothing where the server is not known.
    pub fn in_the_server(&self) -> String {
        self.server.as_ref().map(|server| format!(" in {server}")).unwrap_or_default()
    }
}

/// `General in Tea Room`, or what is known of it: `a voice channel in Tea
/// Room`, `a call`.
impl std::fmt::Display for Place {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let unknown = if self.in_server { "a voice channel" } else { "a call" };
        write!(out, "{}{}", self.channel.as_deref().unwrap_or(unknown), self.in_the_server())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn changed(channel: u64, previous: Option<&str>) -> Option<Change> {
        change(&Event { kind: 12, account: 1, channel, guild: 9, user: 2, message: 0, text: "", previous, json: "{}" })
    }

    #[test]
    fn joins_leaves_and_moves_are_told_apart() {
        assert_eq!(changed(11, Some("0")), Some(Change::Joined(11)));
        assert_eq!(changed(11, None), Some(Change::Joined(11)));
        assert_eq!(changed(12, Some("11")), Some(Change::Moved(11, 12)));
        assert_eq!(changed(0, Some("11")), Some(Change::Left(11)));
        // A mute or deafen keeps the channel.
        assert_eq!(changed(11, Some("11")), None);
        // A leave from where the host never saw them is not told.
        assert_eq!(changed(0, None), None);
        assert_eq!(changed(0, Some("0")), None);
    }

    #[test]
    fn a_place_is_said_as_far_as_it_is_known() {
        let place = |channel: Option<&str>, server: Option<&str>, in_server| {
            Place { channel: channel.map(str::to_owned), server: server.map(str::to_owned), in_server }.to_string()
        };
        assert_eq!(place(Some("General"), Some("Tea Room"), true), "General in Tea Room");
        assert_eq!(place(None, Some("Tea Room"), true), "a voice channel in Tea Room");
        assert_eq!(place(None, None, true), "a voice channel");
        assert_eq!(place(None, None, false), "a call");
        assert_eq!(place(Some("Club"), None, false), "Club");
    }
}
