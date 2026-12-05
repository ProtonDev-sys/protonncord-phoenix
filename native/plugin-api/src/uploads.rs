//! `protoncord.uploads`: the files the user attaches to a message. A
//! plugin's hook is given each file as the message is sent, and can rename
//! it or replace its contents before it is uploaded.

use super::*;

pub const UPLOADS_INTERFACE_NAME: &str = "protoncord.uploads";
pub const UPLOADS_INTERFACE_VERSION: u32 = 1;
/// The largest file given to hooks. Larger files are uploaded as they are.
pub const MAX_UPLOAD_FILE: usize = 32 << 20;
/// The longest name a hook may give a file, in bytes.
pub const MAX_UPLOAD_NAME: usize = 255;

/// A hook's answer: leave the file as it is.
pub const UPLOAD_PASS: u8 = 0;
/// A hook's answer: it wrote a new name, new contents, or both.
pub const UPLOAD_REPLACE: u8 = 1;

/// `(user, account, channel, file, name, bytes)`: called with each file of
/// a message the user sends, outside conversations Secure Messaging
/// protects. Returns `UPLOAD_PASS`, or `UPLOAD_REPLACE` having written the
/// file's new name to `name`, its new contents to `bytes`, or both; what it
/// does not write stays as it was.
pub type UploadHookFn =
    unsafe extern "C" fn(*mut c_void, u64, u64, *const PcFileV1, *const TextSinkV1, *const BytesSinkV1) -> u8;
pub type UploadsSetHookFn = unsafe extern "C" fn(*mut c_void, Option<UploadHookFn>, *mut c_void) -> Status;

#[repr(C)]
pub struct UploadsApiV1 {
    pub struct_size: u32,
    pub version: u32,
    pub context: *mut c_void,
    /// Sets, or with `None` removes, this plugin's upload hook; unloading
    /// removes it. Needs `messages: rewrite` and `messages: files`.
    pub set_hook: UploadsSetHookFn,
}

impl Host {
    pub fn uploads(self) -> Result<Uploads, Status> {
        let table = self.lookup::<UploadsApiV1>(UPLOADS_INTERFACE_NAME, UPLOADS_INTERFACE_VERSION)?;
        // SAFETY: lookup grants access to the size/version prefix. The rest is size-checked.
        let valid = unsafe {
            (*table).struct_size as usize >= size_of::<UploadsApiV1>()
                && (*table).version >= UPLOADS_INTERFACE_VERSION
                && (&raw const (*table).set_hook).cast::<Option<UploadsSetHookFn>>().read().is_some()
        };
        valid.then_some(Uploads { table }).ok_or(INCOMPATIBLE_ABI)
    }
}

#[derive(Clone, Copy)]
pub struct Uploads {
    table: *const UploadsApiV1,
}

// SAFETY: the host owns the immutable table for the plugin's lifetime.
unsafe impl Send for Uploads {}
unsafe impl Sync for Uploads {}

/// A file the user is sending.
pub struct Upload<'a> {
    pub account: u64,
    pub channel: u64,
    /// Its name, as the user attached it or as a hook before this one left
    /// it.
    pub name: &'a str,
    /// Its type as Phoenix or its first bytes give it, such as `image/png`;
    /// empty when not known.
    pub mime: &'a str,
    pub bytes: &'a [u8],
    pub spoiler: bool,
}

/// What a hook does to a file: `None` in a field leaves it as it was.
#[derive(Default)]
pub struct Replacement {
    pub name: Option<String>,
    pub bytes: Option<Vec<u8>>,
}

type BoxedUploadHook = Box<dyn Fn(&Upload<'_>) -> Option<Replacement> + Send + Sync>;

impl Uploads {
    /// Sets this plugin's upload hook: given each file of a message being
    /// sent, it returns a new name, new contents or both, or `None` to leave
    /// the file. Phoenix waits for it to send, so it must be quick.
    pub fn set(self, hook: impl Fn(&Upload<'_>) -> Option<Replacement> + Send + Sync + 'static) -> Result<(), Status> {
        // The hook lives until the plugin unloads; replacing it keeps the
        // old one, which the host may still be calling.
        let user: *mut BoxedUploadHook = Box::into_raw(Box::new(Box::new(hook)));
        let table = unsafe { &*self.table };
        // SAFETY: the trampoline matches the hook's type and `user` lives
        // for as long as the plugin.
        status_result(unsafe { (table.set_hook)(table.context, Some(upload_trampoline), user.cast()) })
    }

    /// Removes this plugin's upload hook.
    pub fn clear(self) -> Result<(), Status> {
        let table = unsafe { &*self.table };
        status_result(unsafe { (table.set_hook)(table.context, None, std::ptr::null_mut()) })
    }
}

unsafe extern "C" fn upload_trampoline(
    user: *mut c_void,
    account: u64,
    channel: u64,
    file: *const PcFileV1,
    name: *const TextSinkV1,
    bytes: *const BytesSinkV1,
) -> u8 {
    catch_boundary(|| {
        if file.is_null() || name.is_null() || bytes.is_null() {
            return UPLOAD_PASS;
        }
        // SAFETY: `user` is the hook `Uploads::set` registered; the file and
        // sinks are lent for this call.
        let hook = unsafe { &*user.cast::<BoxedUploadHook>() };
        let file = unsafe { &*file };
        let (Ok(file_name), Ok(mime), Ok(data)) = (unsafe { file.name.as_str() }, unsafe { file.mime.as_str() }, unsafe {
            file.data.as_slice()
        }) else {
            return UPLOAD_PASS;
        };
        let upload = Upload { account, channel, name: file_name, mime, bytes: data, spoiler: file.spoiler != 0 };
        let Some(replacement) = hook(&upload) else { return UPLOAD_PASS };
        if replacement.name.is_none() && replacement.bytes.is_none() {
            return UPLOAD_PASS;
        }
        // SAFETY: the host's sinks live for this call.
        unsafe {
            if let Some(new_name) = &replacement.name {
                ((*name).write)((*name).context, PcStr::from_borrowed(new_name));
            }
            if let Some(new_bytes) = &replacement.bytes {
                ((*bytes).write)((*bytes).context, PcBytes::from_borrowed(new_bytes));
            }
        }
        UPLOAD_REPLACE
    })
    .unwrap_or(UPLOAD_PASS)
}

/// Whether `name` can be given to a file: 1 to `MAX_UPLOAD_NAME` bytes,
/// no folders, no control characters and none of the characters Windows
/// refuses in a file name, and not only dots or spaces.
pub fn is_upload_name(name: &str) -> bool {
    (1..=MAX_UPLOAD_NAME).contains(&name.len())
        && !name.chars().any(|c| c.is_control() || matches!(c, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|'))
        && !name.chars().all(|c| c == '.' || c == ' ')
}

/// A file name's extension, lowercase, without the dot: `None` without
/// one, or for a name that is only an extension (`.gitignore`).
pub fn file_extension(name: &str) -> Option<String> {
    let (stem, extension) = name.rsplit_once('.')?;
    (!stem.is_empty() && !extension.is_empty()).then(|| extension.to_ascii_lowercase())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_table_has_the_c_layout() {
        assert_eq!(std::mem::offset_of!(UploadsApiV1, set_hook), 16);
        assert_eq!(size_of::<UploadsApiV1>(), 24);
    }

    #[test]
    fn file_names_are_plain() {
        assert!(is_upload_name("holiday photo.png"));
        assert!(is_upload_name("ünïcödé.txt"));
        for bad in ["", "a/b.png", "a\\b.png", "c:x", "a\nb", "..", " . ", &"a".repeat(256)] {
            assert!(!is_upload_name(bad), "{bad:?}");
        }
    }

    #[test]
    fn extensions_are_lowercase() {
        assert_eq!(file_extension("Photo.JFIF").as_deref(), Some("jfif"));
        assert_eq!(file_extension("archive.tar.gz").as_deref(), Some("gz"));
        assert_eq!(file_extension(".gitignore"), None);
        assert_eq!(file_extension("README"), None);
        assert_eq!(file_extension("trailing."), None);
    }
}
