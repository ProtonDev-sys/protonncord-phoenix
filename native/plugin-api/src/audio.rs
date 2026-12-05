//! `protoncord.audio`: Phoenix's own sounds. A plugin can have Phoenix play
//! a sound file of its choosing in place of one of its sounds, and ask the
//! user for a sound file.

use super::*;

pub const AUDIO_INTERFACE_NAME: &str = "protoncord.audio";
pub const AUDIO_INTERFACE_VERSION: u32 = 1;
/// The largest sound file `set_sound` takes and `choose_file` reads.
pub const MAX_SOUND_BYTES: usize = 8 << 20;
/// The longest sound name.
pub const MAX_SOUND_NAME: usize = 64;

/// `(context, name, bytes)`: Phoenix plays `bytes`, an MP3, WAV, Ogg
/// Vorbis, FLAC or MP4 audio file, wherever it would play its sound
/// `name` (such as `message1`); empty `bytes` gives the sound back to
/// Phoenix. Needs `discord: notifications`.
pub type AudioSetSoundFn = unsafe extern "C" fn(*mut c_void, PcStr, PcBytes) -> Status;
/// `(context, name, bytes)`: opens Windows' Open dialog for a sound file
/// and writes the chosen file's name and contents. `CANCELLED` when the
/// user chose none. Needs `discord: notifications` and `desktop: dialogs`.
pub type AudioChooseFileFn = unsafe extern "C" fn(*mut c_void, *const TextSinkV1, *const BytesSinkV1) -> Status;
/// `(context, name, other)`: Phoenix plays its own sound `other` wherever
/// it would play its sound `name` (such as `call_ringing_beat` for
/// `call_ringing`); an empty `other` gives the sound back to Phoenix. Needs
/// `discord: notifications`.
pub type AudioUseSoundFn = unsafe extern "C" fn(*mut c_void, PcStr, PcStr) -> Status;

#[repr(C)]
pub struct AudioApiV1 {
    pub struct_size: u32,
    pub version: u32,
    pub context: *mut c_void,
    pub set_sound: AudioSetSoundFn,
    pub choose_file: AudioChooseFileFn,
    /// Plays another of Phoenix's sounds in place of one. Appended in ABI
    /// 1.9: hosts that end the table before it lack it, so check
    /// `struct_size`.
    pub use_sound: AudioUseSoundFn,
}

impl Host {
    pub fn audio(self) -> Result<Audio, Status> {
        let table = self.lookup::<AudioApiV1>(AUDIO_INTERFACE_NAME, AUDIO_INTERFACE_VERSION)?;
        // SAFETY: lookup grants access to the size/version prefix. The rest is size-checked.
        let valid = unsafe {
            (*table).struct_size as usize >= std::mem::offset_of!(AudioApiV1, use_sound)
                && (*table).version >= AUDIO_INTERFACE_VERSION
                && (&raw const (*table).set_sound).cast::<Option<AudioSetSoundFn>>().read().is_some()
                && (&raw const (*table).choose_file).cast::<Option<AudioChooseFileFn>>().read().is_some()
        };
        valid.then_some(Audio { table }).ok_or(INCOMPATIBLE_ABI)
    }
}

#[derive(Clone, Copy)]
pub struct Audio {
    table: *const AudioApiV1,
}

// SAFETY: the host owns the immutable table for the plugin's lifetime.
unsafe impl Send for Audio {}
unsafe impl Sync for Audio {}

/// A sound file the user chose.
pub struct ChosenFile {
    /// Its name, without the folder.
    pub name: String,
    pub bytes: Vec<u8>,
}

impl Audio {
    /// Phoenix plays `bytes` in place of its sound `name` until this is
    /// called again for that sound, or the plugin unloads. Empty `bytes`
    /// gives the sound back to Phoenix.
    pub fn set_sound(self, name: &str, bytes: &[u8]) -> Result<(), Status> {
        let table = unsafe { &*self.table };
        // SAFETY: both live for the call.
        status_result(unsafe { (table.set_sound)(table.context, PcStr::from_borrowed(name), PcBytes::from_borrowed(bytes)) })
    }

    /// Phoenix plays its own sound `other` in place of its sound `name`,
    /// until this is called again for that sound with an empty `other`, or
    /// the plugin unloads. A name Phoenix has no sound for plays nothing.
    /// `UNSUPPORTED` on a host whose table ends before it.
    pub fn use_sound(self, name: &str, other: &str) -> Result<(), Status> {
        // SAFETY: the validated table outlives the plugin; the field is read
        // only when the table holds it.
        unsafe {
            if ((*self.table).struct_size as usize) < size_of::<AudioApiV1>() {
                return Err(UNSUPPORTED);
            }
            let table = &*self.table;
            status_result((table.use_sound)(table.context, PcStr::from_borrowed(name), PcStr::from_borrowed(other)))
        }
    }

    /// Asks the user for a sound file with Windows' Open dialog. `None` when
    /// they chose none. It waits for the user: call it from a task or a
    /// handler of the plugin's own.
    pub fn choose_file(self) -> Result<Option<ChosenFile>, Status> {
        let table = unsafe { &*self.table };
        let mut name = String::new();
        let mut bytes = Vec::new();
        let name_sink = text_sink(&mut name);
        let bytes_sink = bytes_sink(&mut bytes);
        // SAFETY: both sinks live for the call.
        match unsafe { (table.choose_file)(table.context, &raw const name_sink, &raw const bytes_sink) } {
            OK => Ok(Some(ChosenFile { name, bytes })),
            CANCELLED => Ok(None),
            status => Err(status),
        }
    }
}

/// What kind of sound file `bytes` hold, by how they start: `mp3`, `wav`,
/// `ogg`, `flac` or `m4a`, the formats Phoenix plays.
pub fn sound_kind(bytes: &[u8]) -> Option<&'static str> {
    match bytes {
        [b'I', b'D', b'3', ..] => Some("mp3"),
        // An MPEG audio frame's sync word.
        [0xff, second, ..] if second & 0xe0 == 0xe0 && second & 0x06 != 0 => Some("mp3"),
        [b'R', b'I', b'F', b'F', _, _, _, _, b'W', b'A', b'V', b'E', ..] => Some("wav"),
        [b'O', b'g', b'g', b'S', ..] => Some("ogg"),
        [b'f', b'L', b'a', b'C', ..] => Some("flac"),
        [_, _, _, _, b'f', b't', b'y', b'p', ..] => Some("m4a"),
        _ => None,
    }
}

/// Whether `name` can name one of Phoenix's sounds: lowercase letters,
/// digits and underscores.
pub fn is_sound_name(name: &str) -> bool {
    (1..=MAX_SOUND_NAME).contains(&name.len())
        && name.bytes().all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_table_has_the_c_layout() {
        assert_eq!(std::mem::offset_of!(AudioApiV1, set_sound), 16);
        assert_eq!(std::mem::offset_of!(AudioApiV1, choose_file), 24);
        assert_eq!(std::mem::offset_of!(AudioApiV1, use_sound), 32);
        assert_eq!(size_of::<AudioApiV1>(), 40);
    }

    #[test]
    fn sound_files_are_known_by_how_they_start() {
        assert_eq!(sound_kind(b"ID3\x04\0\0\0"), Some("mp3"));
        assert_eq!(sound_kind(&[0xff, 0xfb, 0x90, 0x00]), Some("mp3"));
        assert_eq!(sound_kind(b"RIFF\x24\0\0\0WAVEfmt "), Some("wav"));
        assert_eq!(sound_kind(b"OggS\0\x02"), Some("ogg"));
        assert_eq!(sound_kind(b"fLaC\0\0\0\x22"), Some("flac"));
        assert_eq!(sound_kind(b"\0\0\0\x20ftypM4A "), Some("m4a"));
        for other in [&b""[..], b"RIFF\x24\0\0\0AVI ", b"MZ\x90\0", b"%PDF-1.7", b"{\"a\":1}", &[0xff, 0xd8, 0xff, 0xe0]] {
            assert_eq!(sound_kind(other), None, "{other:?}");
        }
    }

    #[test]
    fn sound_names_are_plain() {
        assert!(is_sound_name("message1"));
        assert!(is_sound_name("call_ringing_beat"));
        for bad in ["", "Message1", "message1.mp3", "../x", "a b", &"a".repeat(65)] {
            assert!(!is_sound_name(bad), "{bad}");
        }
    }
}
