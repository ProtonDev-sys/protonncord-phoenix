//! `protoncord.navigation`: the channel the user has open, and the channel
//! Phoenix opens when it starts.

use super::*;

pub const NAVIGATION_INTERFACE_NAME: &str = "protoncord.navigation";
pub const NAVIGATION_INTERFACE_VERSION: u32 = 1;

/// Called on a host thread of the plugin's own with each channel the user
/// opens in Phoenix's main view: `(user, channel)`. The return value is
/// ignored.
pub type NavigationFn = unsafe extern "C" fn(*mut c_void, u64) -> Status;
pub type NavigationCurrentFn = unsafe extern "C" fn(*mut c_void, *mut u64) -> Status;
pub type NavigationWatchFn = unsafe extern "C" fn(*mut c_void, Option<NavigationFn>, *mut c_void) -> Status;
pub type NavigationSetStartChannelFn = unsafe extern "C" fn(*mut c_void, u64) -> Status;

#[repr(C)]
pub struct NavigationApiV1 {
    pub struct_size: u32,
    pub version: u32,
    pub context: *mut c_void,
    /// Writes the channel open in Phoenix's main view. `NOT_FOUND` before
    /// the user has opened one. Needs `account:conversations`.
    pub current: NavigationCurrentFn,
    /// Sets, or with `None` removes, this plugin's watcher: it is told the
    /// channel open now, then each channel the user opens. Unloading
    /// removes it. Needs `account:conversations`.
    pub watch: NavigationWatchFn,
    /// The channel Phoenix opens when it next starts, as a `discord://`
    /// link would; 0 clears it. It stays until changed and is used while
    /// the plugin is switched on. Needs `discord:interface`.
    pub set_start_channel: NavigationSetStartChannelFn,
}

type BoxedWatcher = Box<dyn Fn(u64) + Send + Sync>;

#[derive(Clone, Copy)]
pub struct Navigation {
    table: *const NavigationApiV1,
}

// SAFETY: the host owns the immutable table for the plugin's lifetime.
unsafe impl Send for Navigation {}
unsafe impl Sync for Navigation {}

impl Host {
    pub fn navigation(self) -> Result<Navigation, Status> {
        let table = self.lookup::<NavigationApiV1>(NAVIGATION_INTERFACE_NAME, NAVIGATION_INTERFACE_VERSION)?;
        // SAFETY: lookup grants access to the size/version prefix. The rest is size-checked.
        let valid = unsafe {
            (*table).struct_size as usize >= size_of::<NavigationApiV1>()
                && (*table).version >= NAVIGATION_INTERFACE_VERSION
                && (&raw const (*table).current).cast::<Option<NavigationCurrentFn>>().read().is_some()
                && (&raw const (*table).watch).cast::<Option<NavigationWatchFn>>().read().is_some()
                && (&raw const (*table).set_start_channel).cast::<Option<NavigationSetStartChannelFn>>().read().is_some()
        };
        valid.then_some(Navigation { table }).ok_or(INCOMPATIBLE_ABI)
    }
}

impl Navigation {
    /// The channel open in Phoenix's main view, or `None` before the user
    /// has opened one.
    pub fn current(self) -> Result<Option<u64>, Status> {
        let table = unsafe { &*self.table };
        let mut channel = 0u64;
        // SAFETY: `channel` is writable for the call.
        match unsafe { (table.current)(table.context, &mut channel) } {
            OK => Ok(Some(channel)),
            NOT_FOUND => Ok(None),
            status => Err(status),
        }
    }

    /// Calls `watcher` with the channel open now, then with each channel the
    /// user opens, on a thread of the plugin's own. Replaces the plugin's
    /// earlier watcher.
    pub fn watch(self, watcher: impl Fn(u64) + Send + Sync + 'static) -> Result<(), Status> {
        // The watcher lives until the plugin unloads; replacing it keeps the
        // old one, which the host may still be calling.
        let user: *mut BoxedWatcher = Box::into_raw(Box::new(Box::new(watcher)));
        let table = unsafe { &*self.table };
        // SAFETY: the trampoline matches the watcher's type and `user` lives
        // for as long as the plugin.
        status_result(unsafe { (table.watch)(table.context, Some(navigation_trampoline), user.cast()) })
    }

    /// Stops watching.
    pub fn unwatch(self) -> Result<(), Status> {
        let table = unsafe { &*self.table };
        status_result(unsafe { (table.watch)(table.context, None, ptr::null_mut()) })
    }

    /// Phoenix opens `channel` when it next starts; 0 clears it.
    pub fn set_start_channel(self, channel: u64) -> Result<(), Status> {
        let table = unsafe { &*self.table };
        status_result(unsafe { (table.set_start_channel)(table.context, channel) })
    }
}

unsafe extern "C" fn navigation_trampoline(user: *mut c_void, channel: u64) -> Status {
    catch_boundary(|| {
        // SAFETY: `user` is the watcher `Navigation::watch` registered.
        let watcher = unsafe { &*user.cast::<BoxedWatcher>() };
        watcher(channel);
        OK
    })
    .unwrap_or(PLUGIN_PANICKED)
}
