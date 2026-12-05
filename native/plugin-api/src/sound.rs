//! `protoncord.sound`: short sounds a plugin plays through Phoenix.

use super::*;

pub const SOUND_INTERFACE_NAME: &str = "protoncord.sound";
pub const SOUND_INTERFACE_VERSION: u32 = 1;
// The largest clip is `MAX_SOUND_BYTES`, `protoncord.audio`'s largest file.
/// The longest clip, once decoded.
pub const MAX_SOUND_SECONDS: u32 = 30;
/// The most clips of one plugin playing at once; past that, `play` answers
/// `CONFLICT`.
pub const MAX_SOUNDS_PLAYING: usize = 16;
/// The most key sounds a plugin may add.
pub const MAX_KEY_SOUNDS: usize = 32;
/// The longest key sound, in milliseconds.
pub const MAX_KEY_SOUND_MS: u32 = 2000;

/// A `play` flag: play only while Phoenix's window is in front.
pub const SOUND_FOCUSED_ONLY: u32 = 1;
/// The flags `play` knows.
pub const SOUND_KNOWN_FLAGS: u32 = SOUND_FOCUSED_ONLY;

/// Keys a key sound is played for. Backspace and Enter fall back to
/// `SOUND_KEY_OTHER` when the plugin added none of their own; Caps Lock
/// and the arrows play only their own. Modifiers and media keys play none.
pub const SOUND_KEY_OTHER: u32 = 0;
pub const SOUND_KEY_BACKSPACE: u32 = 1;
pub const SOUND_KEY_ENTER: u32 = 2;
pub const SOUND_KEY_CAPS_LOCK: u32 = 3;
pub const SOUND_KEY_ARROW: u32 = 4;

pub type SoundPlayFn = unsafe extern "C" fn(*mut c_void, PcBytes, u32, u32) -> Status;
pub type SoundStopFn = unsafe extern "C" fn(*mut c_void) -> Status;
pub type SoundAddKeySoundFn = unsafe extern "C" fn(*mut c_void, u32, PcBytes, u32) -> Status;
pub type SoundClearKeySoundsFn = unsafe extern "C" fn(*mut c_void) -> Status;

#[repr(C)]
pub struct SoundApiV1 {
    pub struct_size: u32,
    pub version: u32,
    pub context: *mut c_void,
    /// Plays a WAV (PCM or float) or MP3 clip at `volume` percent (0 to
    /// 100), alongside whatever else is playing; returns once it is decoded.
    /// With `SOUND_FOCUSED_ONLY` in `flags`, it plays only while Phoenix's
    /// window is in front. `INVALID_ARGUMENT` for audio the host cannot read,
    /// a clip too big or too long, or unknown flags; `CONFLICT` while
    /// `MAX_SOUNDS_PLAYING` of the plugin's clips play.
    pub play: SoundPlayFn,
    /// Stops this plugin's clips.
    pub stop: SoundStopFn,
    /// Adds a clip the host plays at `volume` percent each time a key of
    /// the kind (`SOUND_KEY_*`) is pressed in Phoenix's windows, one picked
    /// at random when there are several. The plugin is never told of keys.
    pub add_key_sound: SoundAddKeySoundFn,
    /// Removes this plugin's key sounds; unloading removes them too.
    pub clear_key_sounds: SoundClearKeySoundsFn,
}

#[derive(Clone, Copy)]
pub struct Sound {
    table: *const SoundApiV1,
}

// SAFETY: the host owns the immutable table for the plugin's lifetime.
unsafe impl Send for Sound {}
unsafe impl Sync for Sound {}

impl Host {
    pub fn sound(self) -> Result<Sound, Status> {
        let table = self.lookup::<SoundApiV1>(SOUND_INTERFACE_NAME, SOUND_INTERFACE_VERSION)?;
        // SAFETY: lookup grants access to the size/version prefix. The rest is size-checked.
        let valid = unsafe {
            (*table).struct_size as usize >= size_of::<SoundApiV1>()
                && (*table).version >= SOUND_INTERFACE_VERSION
                && (&raw const (*table).play).cast::<Option<SoundPlayFn>>().read().is_some()
                && (&raw const (*table).stop).cast::<Option<SoundStopFn>>().read().is_some()
                && (&raw const (*table).add_key_sound).cast::<Option<SoundAddKeySoundFn>>().read().is_some()
                && (&raw const (*table).clear_key_sounds).cast::<Option<SoundClearKeySoundsFn>>().read().is_some()
        };
        valid.then_some(Sound { table }).ok_or(INCOMPATIBLE_ABI)
    }
}

impl Sound {
    /// Plays a WAV or MP3 clip at `volume` percent, with `SOUND_*` flags.
    pub fn play(self, clip: &[u8], volume: u32, flags: u32) -> Result<(), Status> {
        let table = unsafe { &*self.table };
        // SAFETY: the clip is lent for this call.
        status_result(unsafe { (table.play)(table.context, PcBytes::from_borrowed(clip), volume, flags) })
    }

    /// Stops this plugin's clips.
    pub fn stop(self) -> Result<(), Status> {
        let table = unsafe { &*self.table };
        status_result(unsafe { (table.stop)(table.context) })
    }

    /// Adds a clip played at `volume` percent when a key of `kind` is
    /// pressed in Phoenix's windows.
    pub fn add_key_sound(self, kind: u32, clip: &[u8], volume: u32) -> Result<(), Status> {
        let table = unsafe { &*self.table };
        // SAFETY: the clip is lent for this call.
        status_result(unsafe { (table.add_key_sound)(table.context, kind, PcBytes::from_borrowed(clip), volume) })
    }

    /// Removes this plugin's key sounds.
    pub fn clear_key_sounds(self) -> Result<(), Status> {
        let table = unsafe { &*self.table };
        status_result(unsafe { (table.clear_key_sounds)(table.context) })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_table_is_laid_out_as_the_header_says() {
        assert_eq!(size_of::<SoundApiV1>(), 48);
        assert_eq!(std::mem::offset_of!(SoundApiV1, play), 16);
        assert_eq!(std::mem::offset_of!(SoundApiV1, clear_key_sounds), 40);
    }
}
