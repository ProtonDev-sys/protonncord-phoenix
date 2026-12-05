//! `protoncord.member_list`: the rows of Phoenix's member list.

use super::*;

pub const MEMBER_LIST_INTERFACE_NAME: &str = "protoncord.member_list";
pub const MEMBER_LIST_INTERFACE_VERSION: u32 = 1;
/// A decorator's answer: leave the row as it is.
pub const MEMBER_LIST_PASS: u8 = 0;
/// A decorator's answer: draw it as the JSON written to the sink says.
pub const MEMBER_LIST_CHANGE: u8 = 1;
/// The longest answer a decorator may write.
pub const MAX_MEMBER_LIST_OUTPUT: usize = 16 << 10;

/// Called with each member whose row the member list is about to draw, on a
/// host worker thread: `(user, guild, member, channel, json, sink)`.
/// `member` is the member's user ID; `channel` is the channel whose list it
/// is. `json` describes the row (see `docs/plugin-api.md`). Returns
/// `MEMBER_LIST_PASS`, or `MEMBER_LIST_CHANGE` having written a JSON object
/// saying what to draw instead.
pub type MemberListFn = unsafe extern "C" fn(*mut c_void, u64, u64, u64, PcStr, *const TextSinkV1) -> u8;
pub type MemberListSetDecoratorFn = unsafe extern "C" fn(*mut c_void, Option<MemberListFn>, *mut c_void) -> Status;
pub type MemberListRefreshFn = unsafe extern "C" fn(*mut c_void) -> Status;

#[repr(C)]
pub struct MemberListApiV1 {
    pub struct_size: u32,
    pub version: u32,
    pub context: *mut c_void,
    /// Sets, or with `None` removes, this plugin's decorator; unloading
    /// removes it.
    pub set_decorator: MemberListSetDecoratorFn,
    /// The decorator's answers changed (its settings did): every row shown
    /// is asked about again.
    pub refresh: MemberListRefreshFn,
}

/// A member whose row is about to be drawn, as a decorator sees it.
pub struct Listed<'a> {
    pub guild: u64,
    /// The member's user ID.
    pub member: u64,
    /// The channel whose member list it is.
    pub channel: u64,
    /// The row as JSON: `name`, `color`, `status`, `bot`, `owner`, `roles`,
    /// `permissions`, `presence` and `communication_disabled_until`.
    pub json: &'a str,
}

type BoxedDecorator = Box<dyn Fn(&Listed<'_>) -> Option<String> + Send + Sync>;

#[derive(Clone, Copy)]
pub struct MemberList {
    table: *const MemberListApiV1,
}

// SAFETY: the host owns the immutable table for the plugin's lifetime.
unsafe impl Send for MemberList {}
unsafe impl Sync for MemberList {}

impl Host {
    pub fn member_list(self) -> Result<MemberList, Status> {
        let table = self.lookup::<MemberListApiV1>(MEMBER_LIST_INTERFACE_NAME, MEMBER_LIST_INTERFACE_VERSION)?;
        // SAFETY: lookup grants access to the size/version prefix. The rest is size-checked.
        let valid = unsafe {
            (*table).struct_size as usize >= size_of::<MemberListApiV1>()
                && (*table).version >= MEMBER_LIST_INTERFACE_VERSION
                && (&raw const (*table).set_decorator).cast::<Option<MemberListSetDecoratorFn>>().read().is_some()
                && (&raw const (*table).refresh).cast::<Option<MemberListRefreshFn>>().read().is_some()
        };
        valid.then_some(MemberList { table }).ok_or(INCOMPATIBLE_ABI)
    }
}

impl MemberList {
    /// Sets this plugin's decorator: given each member whose row is about
    /// to be drawn, it returns the JSON object saying what to draw instead,
    /// or `None` to leave it. Its answer is kept until what the row is told
    /// changes or [`MemberList::refresh`] is called.
    pub fn set(self, decorator: impl Fn(&Listed<'_>) -> Option<String> + Send + Sync + 'static) -> Result<(), Status> {
        // The decorator lives until the plugin unloads; replacing it keeps
        // the old one, which the host may still be calling.
        let user: *mut BoxedDecorator = Box::into_raw(Box::new(Box::new(decorator)));
        let table = unsafe { &*self.table };
        // SAFETY: the trampoline matches the decorator's type and `user`
        // lives for as long as the plugin.
        status_result(unsafe { (table.set_decorator)(table.context, Some(member_list_trampoline), user.cast()) })
    }

    /// Removes this plugin's decorator.
    pub fn clear(self) -> Result<(), Status> {
        let table = unsafe { &*self.table };
        status_result(unsafe { (table.set_decorator)(table.context, None, ptr::null_mut()) })
    }

    /// Asks again about every row shown, as the decorator's answers have
    /// changed.
    pub fn refresh(self) -> Result<(), Status> {
        let table = unsafe { &*self.table };
        status_result(unsafe { (table.refresh)(table.context) })
    }
}

unsafe extern "C" fn member_list_trampoline(
    user: *mut c_void,
    guild: u64,
    member: u64,
    channel: u64,
    json: PcStr,
    sink: *const TextSinkV1,
) -> u8 {
    catch_boundary(|| {
        // SAFETY: `user` is the decorator `MemberList::set` registered; the
        // text and sink are lent for this call.
        let decorator = unsafe { &*user.cast::<BoxedDecorator>() };
        let Ok(json) = (unsafe { json.as_str() }) else { return MEMBER_LIST_PASS };
        let Some(answer) = decorator(&Listed { guild, member, channel, json }) else { return MEMBER_LIST_PASS };
        if sink.is_null() || answer.len() > MAX_MEMBER_LIST_OUTPUT {
            return MEMBER_LIST_PASS;
        }
        // SAFETY: the host's sink lives for this call.
        unsafe { ((*sink).write)((*sink).context, PcStr::from_borrowed(&answer)) };
        MEMBER_LIST_CHANGE
    })
    .unwrap_or(MEMBER_LIST_PASS)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_table_is_laid_out_as_the_header_says() {
        assert_eq!(size_of::<MemberListApiV1>(), 32);
        assert_eq!(std::mem::offset_of!(MemberListApiV1, refresh), 24);
    }
}
