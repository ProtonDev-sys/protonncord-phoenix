//! Sounds for plugins that play them: Equicord's own clips, fetched from
//! its Equibored repository, small WAV reading and writing, and the
//! numbers their settings take.

use protoncord_phoenix_api::{Host, Request, sound_kind};
use std::{
    fs,
    path::{Path, PathBuf},
    sync::atomic::{AtomicU32, Ordering},
    time::Duration,
};

/// Where Equicord keeps its plugins' sounds.
pub const EQUIBORED: &str = "https://raw.githubusercontent.com/Equicord/Equibored/main/sounds/";
/// The largest clip fetched.
const MOST: usize = 4 << 20;

/// Clips fetched from Equibored, each once: they are kept in the plugin's
/// folder, so that they need no network later, and no memory while none
/// plays.
pub struct Clips {
    host: Host,
    folder: Option<PathBuf>,
}

impl Clips {
    pub fn new(host: Host) -> Self {
        Self { host, folder: host.data_dir().ok().map(|folder| folder.join("clips")) }
    }

    /// The clip at `path` under Equibored's sounds, fetched the first time
    /// it is asked for. It waits for the network: call it from a task or an
    /// event, not a settings callback.
    pub fn get(&self, path: &str) -> Result<Vec<u8>, String> {
        self.file(path, &format!("{EQUIBORED}{path}"), MOST, |bytes| sound_kind(bytes).is_some())
    }

    /// The same for any file the plugin may fetch, kept as `name`: `is` says
    /// whether what the link gave is what it should be.
    pub fn file(&self, name: &str, link: &str, most: usize, is: fn(&[u8]) -> bool) -> Result<Vec<u8>, String> {
        let kept = self.folder.as_deref().map(|folder| folder.join(file_name(name)));
        if let Some(bytes) = kept.as_deref().and_then(|file| fs::read(file).ok()).filter(|bytes| is(bytes)) {
            return Ok(bytes);
        }
        let request = Request { max_response: most, timeout: Duration::from_secs(20), ..Request::get(link) };
        let net = self.host.net().map_err(|status| format!("no network access ({status:?})"))?;
        let bytes = match net.request(&request) {
            Ok((200, bytes)) if is(&bytes) => bytes,
            Ok((200, _)) => return Err(format!("{name} is not what it was")),
            Ok((status, _)) => return Err(format!("the answer for {name} was {status}")),
            Err(status) => return Err(format!("{name} could not be fetched ({status:?})")),
        };
        if let Some(file) = kept {
            // One that cannot be kept is fetched again the next time.
            let _ = keep(&file, &bytes);
        }
        Ok(bytes)
    }
}

/// `path` as the name of one file.
fn file_name(path: &str) -> String {
    path.chars().map(|letter| if letter.is_ascii_alphanumeric() || matches!(letter, '.' | '-') { letter } else { '_' }).collect()
}

/// Writes a file whole or not at all: a clip cut short would be kept as if
/// it were one.
fn keep(file: &Path, bytes: &[u8]) -> std::io::Result<()> {
    if let Some(folder) = file.parent() {
        fs::create_dir_all(folder)?;
    }
    // Two fetches of one clip at once write a file each.
    static PARTS: AtomicU32 = AtomicU32::new(0);
    let part = file.with_extension(format!("part{}", PARTS.fetch_add(1, Ordering::Relaxed)));
    fs::write(&part, bytes)?;
    fs::rename(&part, file)
}

/// A whole number of percent from a setting's text, such as "50" or "50%",
/// at most 100; `default` when it is not one.
pub fn percent(text: &str, default: u32) -> u32 {
    text.trim().trim_end_matches('%').trim().parse::<u32>().map_or(default, |value| value.min(100))
}

/// A number from a setting's text within `low..=high`; `default` when it is
/// not one.
pub fn number(text: &str, default: f64, low: f64, high: f64) -> f64 {
    text.trim().parse::<f64>().ok().filter(|value| value.is_finite()).map_or(default, |value| value.clamp(low, high))
}

/// A mono clip, as samples from -1 to 1.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Mono {
    pub rate: u32,
    pub samples: Vec<f32>,
}

/// Reads a 16 or 24-bit PCM WAV file's first channel.
pub fn read_wav(bytes: &[u8]) -> Option<Mono> {
    if bytes.len() < 12 || &bytes[..4] != b"RIFF" || &bytes[8..12] != b"WAVE" {
        return None;
    }
    let field = |at: usize, size: usize| bytes.get(at..at + size);
    let (mut format, mut data) = (None, None);
    let mut at = 12usize;
    while at + 8 <= bytes.len() && (format.is_none() || data.is_none()) {
        let size = u32::from_le_bytes(field(at + 4, 4)?.try_into().ok()?) as usize;
        let start = at + 8;
        let end = start.saturating_add(size).min(bytes.len());
        match &bytes[at..at + 4] {
            b"fmt " => format = Some(&bytes[start..end]),
            b"data" => data = Some(&bytes[start..end]),
            _ => {}
        }
        at = start.saturating_add(size).saturating_add(size & 1);
    }
    let (format, data) = (format?, data?);
    let read16 = |at: usize| Some(u16::from_le_bytes(format.get(at..at + 2)?.try_into().ok()?));
    let (tag, channels, bits) = (read16(0)?, read16(2)?, read16(14)?);
    let rate = u32::from_le_bytes(format.get(4..8)?.try_into().ok()?);
    if tag != 1 || channels == 0 || !(bits == 16 || bits == 24) || rate == 0 {
        return None;
    }
    let width = usize::from(bits / 8);
    let samples = data
        .chunks_exact(width * usize::from(channels))
        .map(|frame| match width {
            2 => f32::from(i16::from_le_bytes([frame[0], frame[1]])) / 32768.0,
            _ => (i32::from_le_bytes([0, frame[0], frame[1], frame[2]]) >> 8) as f32 / 8_388_608.0,
        })
        .collect();
    Some(Mono { rate, samples })
}

/// A 16-bit mono WAV file of `samples`.
pub fn write_wav(rate: u32, samples: &[f32]) -> Vec<u8> {
    let length = samples.len() * 2;
    let mut bytes = Vec::with_capacity(44 + length);
    bytes.extend_from_slice(b"RIFF");
    bytes.extend_from_slice(&(36 + length as u32).to_le_bytes());
    bytes.extend_from_slice(b"WAVEfmt ");
    bytes.extend_from_slice(&16u32.to_le_bytes());
    bytes.extend_from_slice(&1u16.to_le_bytes());
    bytes.extend_from_slice(&1u16.to_le_bytes());
    bytes.extend_from_slice(&rate.to_le_bytes());
    bytes.extend_from_slice(&(rate * 2).to_le_bytes());
    bytes.extend_from_slice(&2u16.to_le_bytes());
    bytes.extend_from_slice(&16u16.to_le_bytes());
    bytes.extend_from_slice(b"data");
    bytes.extend_from_slice(&(length as u32).to_le_bytes());
    for sample in samples {
        bytes.extend_from_slice(&((sample.clamp(-1.0, 1.0) * 32767.0) as i16).to_le_bytes());
    }
    bytes
}

/// A small random number source, for sounds' variety.
pub struct Random(u64);

impl Random {
    pub fn new() -> Self {
        let seed = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0x9e37_79b9_7f4a_7c15, |since| since.as_nanos() as u64);
        Self(seed | 1)
    }

    /// A number from 0 up to 1.
    pub fn unit(&mut self) -> f64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 11) as f64 / (1u64 << 53) as f64
    }
}

impl Default for Random {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_text_becomes_numbers() {
        assert_eq!(percent(" 40% ", 50), 40);
        assert_eq!(percent("250", 50), 100);
        assert_eq!(percent("loud", 50), 50);
        assert_eq!(number("1.25", 1.0, 0.5, 2.0), 1.25);
        assert_eq!(number("9", 1.0, 0.5, 2.0), 2.0);
        assert_eq!(number("NaN", 1.0, 0.5, 2.0), 1.0);
    }

    #[test]
    fn a_clip_is_kept_whole_under_one_name() {
        assert_eq!(file_name("keyboardSounds/osu/key-press-1.mp3"), "keyboardSounds_osu_key-press-1.mp3");
        assert_eq!(file_name("../../x"), ".._.._x");
        let folder = std::env::temp_dir().join(format!("protonncord-clips-{}", std::process::id()));
        let file = folder.join(file_name("moyai/moyai.mp3"));
        keep(&file, b"ID3 one").unwrap();
        keep(&file, b"ID3 two").unwrap();
        assert_eq!(fs::read(&file).unwrap(), b"ID3 two");
        assert_eq!(fs::read_dir(&folder).unwrap().count(), 1);
        let _ = fs::remove_dir_all(&folder);
    }

    #[test]
    fn a_written_wav_reads_back() {
        let samples = [0.0, 0.5, -0.5, 1.0];
        let bytes = write_wav(22_050, &samples);
        assert_eq!(bytes.len(), 44 + 8);
        let read = read_wav(&bytes).unwrap();
        assert_eq!(read.rate, 22_050);
        for (read, written) in read.samples.iter().zip(samples) {
            assert!((read - written).abs() < 0.001, "{read} {written}");
        }
        assert!(read_wav(b"RIFF....WAVE").is_none());
    }

    #[test]
    fn stereo_and_24_bit_keep_the_first_channel() {
        let mut bytes = write_wav(8000, &[]);
        // Two 24-bit channels: the first half, then a quarter below zero.
        bytes[22] = 2;
        bytes[34] = 24;
        bytes.extend_from_slice(&[0, 0, 0x40, 0, 0, 0xe0]);
        bytes[40] = 6;
        let read = read_wav(&bytes).unwrap();
        assert_eq!(read.samples, [0.5]);
    }

    #[test]
    fn random_numbers_stay_below_one() {
        let mut random = Random::new();
        assert!((0..1000).map(|_| random.unit()).all(|value| (0.0..1.0).contains(&value)));
    }
}
