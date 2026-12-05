//! `protoncord.profiles`: the profiles Phoenix receives, and how they are
//! shown.

use super::*;

pub const PROFILES_INTERFACE_NAME: &str = "protoncord.profiles";
pub const PROFILES_INTERFACE_VERSION: u32 = 1;
/// A hook's answer: show the profile as it is.
pub const PROFILE_PASS: u8 = 0;
/// A hook's answer: show it as the JSON written to the sink says.
pub const PROFILE_CHANGE: u8 = 1;
/// The longest answer a hook may give.
pub const MAX_PROFILE_OUTPUT: usize = 64 << 10;

/// Called with each profile Phoenix receives, before Phoenix reads it:
/// `(user, account, profile_user, guild, json, sink)`. `guild` is the server
/// the profile was asked for, or 0. `json` is the profile as Discord sent
/// it, with what earlier hooks changed. Returns `PROFILE_PASS`, or
/// `PROFILE_CHANGE` having written a JSON object saying what to change.
pub type ProfileHookFn = unsafe extern "C" fn(*mut c_void, u64, u64, u64, PcStr, *const TextSinkV1) -> u8;
pub type ProfilesSetHookFn = unsafe extern "C" fn(*mut c_void, Option<ProfileHookFn>, *mut c_void) -> Status;
pub type ProfilesGetFn = unsafe extern "C" fn(*mut c_void, PcId, *const TextSinkV1) -> Status;

#[repr(C)]
pub struct ProfilesApiV1 {
    pub struct_size: u32,
    pub version: u32,
    pub context: *mut c_void,
    /// Sets, or with `None` removes, this plugin's hook; unloading removes
    /// it.
    pub set_hook: ProfilesSetHookFn,
    /// Writes the last profile Phoenix received for a user, as Discord sent
    /// it; `NOT_FOUND` when it has received none since it started.
    pub get: ProfilesGetFn,
}

/// A profile Phoenix received, as a hook sees it.
pub struct Received<'a> {
    /// The account signed in.
    pub account: u64,
    /// Whose profile it is.
    pub user: u64,
    /// The server it was asked for, or 0.
    pub guild: u64,
    /// The profile as JSON, as Discord's `/users/{id}/profile` sends it:
    /// `user`, `user_profile` (`bio`, `theme_colors`, ...),
    /// `connected_accounts`, `badges`, `guild_member_profile` and the rest.
    pub json: &'a str,
}

type BoxedProfileHook = Box<dyn Fn(&Received<'_>) -> Option<String> + Send + Sync>;

#[derive(Clone, Copy)]
pub struct Profiles {
    table: *const ProfilesApiV1,
}

// SAFETY: the host owns the immutable table for the plugin's lifetime.
unsafe impl Send for Profiles {}
unsafe impl Sync for Profiles {}

impl Host {
    pub fn profiles(self) -> Result<Profiles, Status> {
        let table = self.lookup::<ProfilesApiV1>(PROFILES_INTERFACE_NAME, PROFILES_INTERFACE_VERSION)?;
        // SAFETY: lookup grants access to the size/version prefix. The rest is size-checked.
        let valid = unsafe {
            (*table).struct_size as usize >= size_of::<ProfilesApiV1>()
                && (*table).version >= PROFILES_INTERFACE_VERSION
                && (&raw const (*table).set_hook).cast::<Option<ProfilesSetHookFn>>().read().is_some()
                && (&raw const (*table).get).cast::<Option<ProfilesGetFn>>().read().is_some()
        };
        valid.then_some(Profiles { table }).ok_or(INCOMPATIBLE_ABI)
    }
}

impl Profiles {
    /// Sets this plugin's hook: given each profile Phoenix receives, it
    /// returns the JSON object saying what to change (`lines`, `theme`), or
    /// `None` to leave it. Phoenix waits for it, so it must be quick.
    pub fn set(self, hook: impl Fn(&Received<'_>) -> Option<String> + Send + Sync + 'static) -> Result<(), Status> {
        // The hook lives until the plugin unloads; replacing it keeps the
        // old one, which the host may still be calling.
        let user: *mut BoxedProfileHook = Box::into_raw(Box::new(Box::new(hook)));
        let table = unsafe { &*self.table };
        // SAFETY: the trampoline matches the hook's type and `user` lives
        // for as long as the plugin.
        status_result(unsafe { (table.set_hook)(table.context, Some(profile_trampoline), user.cast()) })
    }

    /// Removes this plugin's hook.
    pub fn clear(self) -> Result<(), Status> {
        let table = unsafe { &*self.table };
        status_result(unsafe { (table.set_hook)(table.context, None, ptr::null_mut()) })
    }

    /// The last profile Phoenix received for `user`, as Discord sent it.
    pub fn get(self, user: u64) -> Result<String, Status> {
        let mut text = String::new();
        let sink = text_sink(&mut text);
        let table = unsafe { &*self.table };
        // SAFETY: the sink lives for this call.
        status_result(unsafe { (table.get)(table.context, user, &raw const sink) })?;
        Ok(text)
    }
}

unsafe extern "C" fn profile_trampoline(
    user: *mut c_void,
    account: u64,
    profile_user: u64,
    guild: u64,
    json: PcStr,
    sink: *const TextSinkV1,
) -> u8 {
    catch_boundary(|| {
        // SAFETY: `user` is the hook `Profiles::set` registered; the text and
        // sink are lent for this call.
        let hook = unsafe { &*user.cast::<BoxedProfileHook>() };
        let Ok(json) = (unsafe { json.as_str() }) else { return PROFILE_PASS };
        let Some(answer) = hook(&Received { account, user: profile_user, guild, json }) else { return PROFILE_PASS };
        if sink.is_null() || answer.len() > MAX_PROFILE_OUTPUT {
            return PROFILE_PASS;
        }
        // SAFETY: the host's sink lives for this call.
        unsafe { ((*sink).write)((*sink).context, PcStr::from_borrowed(&answer)) };
        PROFILE_CHANGE
    })
    .unwrap_or(PROFILE_PASS)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_table_is_laid_out_as_the_header_says() {
        assert_eq!(size_of::<ProfilesApiV1>(), 32);
        assert_eq!(std::mem::offset_of!(ProfilesApiV1, get), 24);
    }
}
