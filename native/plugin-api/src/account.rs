//! `protoncord.account`: what a plugin may read about the signed-in account
//! itself through Discord's API. For now, the devices signed in to it.
//! Nothing here changes the account or signs a device out.
//!
//! Each call waits for Discord's answer, so call it from a task or a
//! handler of the plugin's own, never from a command's `run`.

use super::*;

pub const ACCOUNT_INTERFACE_NAME: &str = "protoncord.account";
pub const ACCOUNT_INTERFACE_VERSION: u32 = 1;

/// `(context, sink)`: the devices signed in to the account, as Discord
/// gives them: `{"user_sessions": [{"id_hash", "approx_last_used_time",
/// "client_info": {"os", "platform", "location"}}]}`. Needs
/// `account: sessions`.
pub type AccountSessionsFn = unsafe extern "C" fn(*mut c_void, *const TextSinkV1) -> Status;

#[repr(C)]
pub struct AccountApiV1 {
    pub struct_size: u32,
    pub version: u32,
    pub context: *mut c_void,
    pub sessions: AccountSessionsFn,
}

impl Host {
    pub fn account(self) -> Result<Account, Status> {
        let table = self.lookup::<AccountApiV1>(ACCOUNT_INTERFACE_NAME, ACCOUNT_INTERFACE_VERSION)?;
        // SAFETY: lookup grants access to the size/version prefix. The rest is size-checked.
        let valid = unsafe {
            (*table).struct_size as usize >= size_of::<AccountApiV1>()
                && (*table).version >= ACCOUNT_INTERFACE_VERSION
                && (&raw const (*table).sessions).cast::<Option<AccountSessionsFn>>().read().is_some()
        };
        valid.then_some(Account { table }).ok_or(INCOMPATIBLE_ABI)
    }
}

#[derive(Clone, Copy)]
pub struct Account {
    table: *const AccountApiV1,
}

// SAFETY: the host owns the immutable table for the plugin's lifetime.
unsafe impl Send for Account {}
unsafe impl Sync for Account {}

impl Account {
    /// The devices signed in to the account, as Discord's JSON:
    /// `user_sessions`, each with `id_hash`, `approx_last_used_time` and
    /// `client_info` (`os`, `platform`, `location`). `INVALID_STATE` before
    /// Phoenix has signed in.
    pub fn sessions(self) -> Result<String, Status> {
        let table = unsafe { &*self.table };
        let mut text = String::new();
        let sink = text_sink(&mut text);
        status_result(unsafe { (table.sessions)(table.context, &raw const sink) })?;
        Ok(text)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_table_has_the_c_layout() {
        assert_eq!(std::mem::offset_of!(AccountApiV1, sessions), 16);
        assert_eq!(size_of::<AccountApiV1>(), 24);
    }
}
