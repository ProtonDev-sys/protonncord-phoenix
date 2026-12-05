//! `protoncord.channels`: servers, their roles and channels, and members'
//! roles, as Phoenix's client state holds them. Nothing is asked of
//! Discord: a plugin is told only what Discord already sent Phoenix.

use super::*;

pub const CHANNELS_INTERFACE_NAME: &str = "protoncord.channels";
pub const CHANNELS_INTERFACE_VERSION: u32 = 1;

/// `(context, guild, sink)`: a server as JSON. `NOT_FOUND` when Phoenix
/// does not hold it. Needs `account: conversations`.
pub type ChannelsGuildFn = unsafe extern "C" fn(*mut c_void, PcId, *const TextSinkV1) -> Status;
/// `(context, guild, user, sink)`: a member's roles in a server as JSON.
/// `NOT_FOUND` when Phoenix has not loaded the member. Needs
/// `account: conversations`.
pub type ChannelsMemberFn = unsafe extern "C" fn(*mut c_void, PcId, PcId, *const TextSinkV1) -> Status;
/// `(context, sink)`: every server Phoenix holds, as a JSON array. Needs
/// `account: conversations`.
pub type ChannelsGuildsFn = unsafe extern "C" fn(*mut c_void, *const TextSinkV1) -> Status;
/// `(context, channel, sink)`: a channel as JSON, with its server.
/// `NOT_FOUND` when neither Phoenix nor the host knows it. Needs
/// `account: conversations`.
pub type ChannelsChannelFn = unsafe extern "C" fn(*mut c_void, PcId, *const TextSinkV1) -> Status;

#[repr(C)]
pub struct ChannelsApiV1 {
    pub struct_size: u32,
    pub version: u32,
    pub context: *mut c_void,
    /// A server: `id`, `name`, `owner_id`, `owner_name`, `icon`,
    /// `description`, `vanity_url_code`, `premium_tier`,
    /// `premium_subscription_count`, `verification_level`, `roles` (every
    /// role, `@everyone` included, highest first), `members_loaded`, and
    /// `member_count` and `online_count` when Discord sent them.
    pub guild: ChannelsGuildFn,
    /// A member: `owner`, `roles` (their IDs, highest first, `@everyone`
    /// left out) and `permissions`, `@everyone`'s and the roles' together.
    pub member: ChannelsMemberFn,
    /// Every server: `[{"id", "name"}]`.
    pub guilds: ChannelsGuildsFn,
    /// A channel: `id`, `guild_id` (`null` outside a server), and `name`
    /// and `type` when known.
    pub channel: ChannelsChannelFn,
}

impl Host {
    pub fn channels(self) -> Result<Channels, Status> {
        let table = self.lookup::<ChannelsApiV1>(CHANNELS_INTERFACE_NAME, CHANNELS_INTERFACE_VERSION)?;
        // SAFETY: lookup grants access to the size/version prefix. The rest is size-checked.
        let valid = unsafe {
            (*table).struct_size as usize >= size_of::<ChannelsApiV1>()
                && (*table).version >= CHANNELS_INTERFACE_VERSION
                && (&raw const (*table).guild).cast::<Option<ChannelsGuildFn>>().read().is_some()
                && (&raw const (*table).member).cast::<Option<ChannelsMemberFn>>().read().is_some()
                && (&raw const (*table).guilds).cast::<Option<ChannelsGuildsFn>>().read().is_some()
                && (&raw const (*table).channel).cast::<Option<ChannelsChannelFn>>().read().is_some()
        };
        valid.then_some(Channels { table }).ok_or(INCOMPATIBLE_ABI)
    }
}

#[derive(Clone, Copy)]
pub struct Channels {
    table: *const ChannelsApiV1,
}

// SAFETY: the host owns the immutable table for the plugin's lifetime.
unsafe impl Send for Channels {}
unsafe impl Sync for Channels {}

impl Channels {
    fn text(self, call: impl FnOnce(&ChannelsApiV1, *const TextSinkV1) -> Status) -> Result<String, Status> {
        let table = unsafe { &*self.table };
        let mut text = String::new();
        let sink = text_sink(&mut text);
        status_result(call(table, &raw const sink))?;
        Ok(text)
    }

    /// A server as JSON; `NOT_FOUND` when Phoenix does not hold it.
    pub fn guild(self, guild: u64) -> Result<String, Status> {
        // SAFETY: the sink lives for the call.
        self.text(|table, sink| unsafe { (table.guild)(table.context, guild, sink) })
    }

    /// A member's roles and permissions in a server as JSON; `NOT_FOUND`
    /// when Phoenix has not loaded the member.
    pub fn member(self, guild: u64, user: u64) -> Result<String, Status> {
        // SAFETY: the sink lives for the call.
        self.text(|table, sink| unsafe { (table.member)(table.context, guild, user, sink) })
    }

    /// Every server Phoenix holds, as a JSON array of `{"id", "name"}`.
    pub fn guilds(self) -> Result<String, Status> {
        // SAFETY: the sink lives for the call.
        self.text(|table, sink| unsafe { (table.guilds)(table.context, sink) })
    }

    /// A channel as JSON, with its server.
    pub fn channel(self, channel: u64) -> Result<String, Status> {
        // SAFETY: the sink lives for the call.
        self.text(|table, sink| unsafe { (table.channel)(table.context, channel, sink) })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_table_has_the_c_layout() {
        assert_eq!(std::mem::offset_of!(ChannelsApiV1, guild), 16);
        assert_eq!(std::mem::offset_of!(ChannelsApiV1, channel), 40);
        assert_eq!(size_of::<ChannelsApiV1>(), 48);
    }
}
