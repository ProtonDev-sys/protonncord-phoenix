//! `protoncord.sound`: short sounds plugins play through Phoenix.
//!
//! A clip is WAV (PCM or float) or MP3 bytes. WAV is read here; MP3 goes
//! through Windows' own MP3 decoder (the Audio Compression Manager's), fed
//! only frames this module has found and checked. Each clip plays on its
//! own `waveOut` stream on a thread of its own, so clips play over each
//! other the way the originals' audio elements do.
//!
//! Key sounds are kept here and played from a hook on the messages
//! Phoenix's UI thread takes, on each key pressed: the plugin that added
//! them is never told of keys.
//!
//! Under a test (`PROTONCORD_TEST_INPUT`) every clip is cut to half a
//! second at 5% at most, and each one played is logged.

use crate::log;
use protoncord_phoenix_api::{
    CONFLICT, ERROR, INVALID_ARGUMENT, MAX_KEY_SOUND_MS, MAX_KEY_SOUNDS, MAX_SOUND_BYTES, MAX_SOUND_SECONDS,
    MAX_SOUNDS_PLAYING, OK, SOUND_FOCUSED_ONLY, SOUND_KEY_ARROW, SOUND_KEY_BACKSPACE, SOUND_KEY_CAPS_LOCK, SOUND_KEY_ENTER,
    SOUND_KEY_OTHER, Status,
};
use std::{
    collections::HashMap,
    sync::{
        Arc, Mutex, PoisonError,
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
    },
    time::Duration,
};
use windows_sys::Win32::{
    Foundation::{LPARAM, LRESULT, WPARAM},
    Media::Audio::{
        ACM_STREAMCONVERTF_BLOCKALIGN, ACM_STREAMCONVERTF_END, ACM_STREAMSIZEF_SOURCE, ACMSTREAMHEADER,
        CALLBACK_NULL, HACMSTREAM, HWAVEOUT, WAVE_MAPPER, WAVEFORMATEX, WAVEHDR, WAVERR_STILLPLAYING,
        acmStreamClose, acmStreamConvert, acmStreamOpen, acmStreamPrepareHeader, acmStreamSize,
        acmStreamUnprepareHeader, waveOutClose, waveOutOpen, waveOutPrepareHeader, waveOutReset,
        waveOutUnprepareHeader, waveOutWrite,
    },
    System::Threading::GetCurrentThreadId,
    UI::WindowsAndMessaging::{CallNextHookEx, GetForegroundWindow, MSG, PM_REMOVE, SetWindowsHookExW, WH_GETMESSAGE},
};

/// The loudest and longest a clip plays under a test.
const TEST_VOLUME: u32 = 5;
const TEST_MILLISECONDS: usize = 500;

/// A decoded clip: 16-bit samples, interleaved when there are two channels.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Clip {
    rate: u32,
    channels: u16,
    samples: Vec<i16>,
    /// What it was decoded from, for the log.
    kind: &'static str,
}

impl Clip {
    fn frames(&self) -> usize {
        self.samples.len() / usize::from(self.channels)
    }

    fn milliseconds(&self) -> u64 {
        self.frames() as u64 * 1000 / u64::from(self.rate)
    }
}

/// Decodes a WAV or MP3 clip of at most `MAX_SOUND_SECONDS`.
pub(crate) fn decode(bytes: &[u8]) -> Result<Clip, &'static str> {
    if bytes.len() > MAX_SOUND_BYTES {
        return Err("the clip is too big");
    }
    let clip = if bytes.starts_with(b"RIFF") { decode_wav(bytes)? } else { decode_mp3(bytes)? };
    if clip.frames() == 0 {
        return Err("the clip has no sound");
    }
    if clip.milliseconds() > u64::from(MAX_SOUND_SECONDS) * 1000 {
        return Err("the clip is too long");
    }
    Ok(clip)
}

fn u16_at(bytes: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_le_bytes(bytes.get(at..at + 2)?.try_into().ok()?))
}

fn u32_at(bytes: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(bytes.get(at..at + 4)?.try_into().ok()?))
}

/// Reads a RIFF WAVE file: 8, 16, 24 or 32-bit PCM, or 32 or 64-bit float.
/// More than two channels keep the first two.
fn decode_wav(bytes: &[u8]) -> Result<Clip, &'static str> {
    const NOT_WAV: &str = "the clip is not WAV audio the host can read";
    if bytes.len() < 12 || &bytes[..4] != b"RIFF" || &bytes[8..12] != b"WAVE" {
        return Err(NOT_WAV);
    }
    let (mut format, mut data) = (None, None);
    let mut at = 12usize;
    while at + 8 <= bytes.len() && (format.is_none() || data.is_none()) {
        let size = u32_at(bytes, at + 4).ok_or(NOT_WAV)? as usize;
        let start = at + 8;
        let end = start.saturating_add(size).min(bytes.len());
        match &bytes[at..at + 4] {
            b"fmt " => format = Some(&bytes[start..end]),
            b"data" => data = Some(&bytes[start..end]),
            _ => {}
        }
        at = start.saturating_add(size).saturating_add(size & 1);
    }
    let (Some(format), Some(data)) = (format, data) else { return Err(NOT_WAV) };
    let mut tag = u16_at(format, 0).ok_or(NOT_WAV)?;
    let channels = u16_at(format, 2).ok_or(NOT_WAV)?;
    let rate = u32_at(format, 4).ok_or(NOT_WAV)?;
    let bits = u16_at(format, 14).ok_or(NOT_WAV)?;
    if tag == 0xfffe {
        // WAVE_FORMAT_EXTENSIBLE: the sub-format GUID starts with the tag.
        tag = u16_at(format, 24).ok_or(NOT_WAV)?;
    }
    if !(1..=8).contains(&channels) || !(8000..=192_000).contains(&rate) {
        return Err(NOT_WAV);
    }
    let sample: fn(&[u8]) -> i16 = match (tag, bits) {
        (1, 8) => |b| (i16::from(b[0]) - 128) << 8,
        (1, 16) => |b| i16::from_le_bytes([b[0], b[1]]),
        (1, 24) => |b| i16::from_le_bytes([b[1], b[2]]),
        (1, 32) => |b| i16::from_le_bytes([b[2], b[3]]),
        (3, 32) => |b| (f32::from_le_bytes([b[0], b[1], b[2], b[3]]).clamp(-1.0, 1.0) * 32767.0) as i16,
        (3, 64) => |b| {
            (f64::from_le_bytes([b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]]).clamp(-1.0, 1.0) * 32767.0) as i16
        },
        _ => return Err(NOT_WAV),
    };
    let width = usize::from(bits / 8);
    let block = width * usize::from(channels);
    let kept = channels.min(2);
    let frames = data.len() / block;
    if frames as u64 > u64::from(MAX_SOUND_SECONDS) * u64::from(rate) {
        return Err("the clip is too long");
    }
    let mut samples = Vec::with_capacity(frames * usize::from(kept));
    for frame in data.chunks_exact(block) {
        for channel in 0..usize::from(kept) {
            samples.push(sample(&frame[channel * width..]));
        }
    }
    Ok(Clip { rate, channels: kept, samples, kind: "WAV" })
}

/// An MPEG audio layer III frame header.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Frame {
    /// 1 for MPEG-1, 2 for MPEG-2 and 2.5.
    version: u8,
    rate: u32,
    channels: u16,
    kilobits: u32,
    /// The frame's length in bytes, its header included.
    length: usize,
}

fn frame_at(bytes: &[u8]) -> Option<Frame> {
    let header = bytes.get(..4)?;
    if header[0] != 0xff || header[1] & 0xe0 != 0xe0 {
        return None;
    }
    let version_bits = (header[1] >> 3) & 3;
    let layer_bits = (header[1] >> 1) & 3;
    // Layer III only, and not the reserved version.
    if layer_bits != 1 || version_bits == 1 {
        return None;
    }
    let bitrate_index = usize::from(header[2] >> 4);
    let rate_index = usize::from((header[2] >> 2) & 3);
    if bitrate_index == 0 || bitrate_index == 15 || rate_index == 3 {
        return None;
    }
    const MPEG1: [u32; 15] = [0, 32, 40, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320];
    const MPEG2: [u32; 15] = [0, 8, 16, 24, 32, 40, 48, 56, 64, 80, 96, 112, 128, 144, 160];
    let (version, kilobits, rate) = match version_bits {
        3 => (1, MPEG1[bitrate_index], [44_100, 48_000, 32_000][rate_index]),
        2 => (2, MPEG2[bitrate_index], [22_050, 24_000, 16_000][rate_index]),
        _ => (2, MPEG2[bitrate_index], [11_025, 12_000, 8_000][rate_index]),
    };
    let padding = usize::from((header[2] >> 1) & 1);
    let per_frame = if version == 1 { 144_000 } else { 72_000 };
    let length = (per_frame * kilobits / rate) as usize + padding;
    let channels = if header[3] >> 6 == 3 { 1 } else { 2 };
    Some(Frame { version, rate, channels, kilobits, length })
}

/// Where the MP3's frames start, past any ID3v2 tag, and its first frame:
/// one whose next frame follows where its length says.
fn first_frame(bytes: &[u8]) -> Option<(usize, Frame)> {
    let mut at = 0;
    if bytes.len() >= 10 && &bytes[..3] == b"ID3" {
        let size = bytes[6..10].iter().fold(0usize, |size, byte| (size << 7) | usize::from(byte & 0x7f));
        let footer = if bytes[5] & 0x10 != 0 { 10 } else { 0 };
        at = 10 + size + footer;
    }
    // Past the tag, the frames start within a little padding.
    let end = bytes.len().min(at.saturating_add(64 << 10));
    while at < end {
        if let Some(frame) = frame_at(&bytes[at..]) {
            let next = at + frame.length;
            let follows = next + 4 > bytes.len()
                || frame_at(&bytes[next..]).is_some_and(|after| after.rate == frame.rate && after.version == frame.version);
            if follows && frame.length > 4 {
                return Some((at, frame));
            }
        }
        at += 1;
    }
    None
}

/// MPEGLAYER3WAVEFORMAT, which `windows-sys` keeps in another feature.
#[repr(C, packed(1))]
struct Mp3Format {
    format: WAVEFORMATEX,
    id: u16,
    flags: u32,
    block_size: u16,
    frames_per_block: u16,
    codec_delay: u16,
}

fn pcm_format(rate: u32, channels: u16) -> WAVEFORMATEX {
    WAVEFORMATEX {
        wFormatTag: 1,
        nChannels: channels,
        nSamplesPerSec: rate,
        nAvgBytesPerSec: rate * u32::from(channels) * 2,
        nBlockAlign: channels * 2,
        wBitsPerSample: 16,
        cbSize: 0,
    }
}

/// Decodes MP3 with Windows' Audio Compression Manager.
fn decode_mp3(bytes: &[u8]) -> Result<Clip, &'static str> {
    const NOT_AUDIO: &str = "the clip is neither WAV nor MP3 audio";
    const CHUNK: usize = 16 << 10;
    let (start, frame) = first_frame(bytes).ok_or(NOT_AUDIO)?;
    let mut data = &bytes[start..];
    if data.len() >= 128 && &data[data.len() - 128..data.len() - 125] == b"TAG" {
        data = &data[..data.len() - 128];
    }
    let mut source = Mp3Format {
        format: WAVEFORMATEX {
            wFormatTag: 0x55,
            nChannels: frame.channels,
            nSamplesPerSec: frame.rate,
            nAvgBytesPerSec: frame.kilobits * 125,
            nBlockAlign: 1,
            wBitsPerSample: 0,
            cbSize: 12,
        },
        // MPEGLAYER3_ID_MPEG, MPEGLAYER3_FLAG_PADDING_OFF.
        id: 1,
        flags: 2,
        block_size: u16::try_from(frame.length).unwrap_or(u16::MAX),
        frames_per_block: 1,
        codec_delay: 1393,
    };
    let mut target = pcm_format(frame.rate, frame.channels);
    let most = frame.rate as usize * usize::from(frame.channels) * 2 * MAX_SOUND_SECONDS as usize;
    let mut stream: HACMSTREAM = std::ptr::null_mut();
    // SAFETY: both formats are complete and live for the call; the stream
    // is closed below.
    let opened = unsafe {
        acmStreamOpen(
            &mut stream,
            std::ptr::null_mut(),
            (&raw mut source).cast(),
            &mut target,
            std::ptr::null_mut(),
            0,
            0,
            0,
        )
    };
    if opened != 0 {
        return Err("Windows has no MP3 decoder for this clip");
    }
    struct Stream(HACMSTREAM);
    impl Drop for Stream {
        fn drop(&mut self) {
            // SAFETY: the stream was opened above, and is closed once.
            unsafe { acmStreamClose(self.0, 0) };
        }
    }
    let stream = Stream(stream);
    let mut room = 0u32;
    // SAFETY: asks the open stream how much one chunk can become.
    if unsafe { acmStreamSize(stream.0, CHUNK as u32, &mut room, ACM_STREAMSIZEF_SOURCE as u32) } != 0 || room == 0 {
        return Err("Windows could not size the decoded MP3");
    }
    let mut input = vec![0u8; CHUNK];
    let mut output = vec![0u8; room as usize];
    let mut header = ACMSTREAMHEADER {
        cbStruct: size_of::<ACMSTREAMHEADER>() as u32,
        pbSrc: input.as_mut_ptr(),
        cbSrcLength: CHUNK as u32,
        pbDst: output.as_mut_ptr(),
        cbDstLength: room,
        ..Default::default()
    };
    // SAFETY: the header's buffers live until it is unprepared below.
    if unsafe { acmStreamPrepareHeader(stream.0, &mut header, 0) } != 0 {
        return Err("Windows could not start decoding the MP3");
    }
    let mut pcm = Vec::new();
    let (mut read, mut pending) = (0usize, 0usize);
    let mut failed = None;
    // Each round takes a chunk or makes sound; this bounds a stuck decoder.
    for _ in 0..(data.len() / 64 + 64) {
        let take = (CHUNK - pending).min(data.len() - read);
        input[pending..pending + take].copy_from_slice(&data[read..read + take]);
        read += take;
        pending += take;
        let last = read == data.len();
        header.cbSrcLength = pending as u32;
        header.cbSrcLengthUsed = 0;
        header.cbDstLengthUsed = 0;
        let flags = if last { ACM_STREAMCONVERTF_END } else { ACM_STREAMCONVERTF_BLOCKALIGN };
        // SAFETY: the prepared header's buffers are live; the call is synchronous.
        if unsafe { acmStreamConvert(stream.0, &mut header, flags) } != 0 {
            failed = Some("Windows could not decode the MP3");
            break;
        }
        let used = (header.cbSrcLengthUsed as usize).min(pending);
        let made = (header.cbDstLengthUsed as usize).min(output.len());
        pcm.extend_from_slice(&output[..made]);
        if pcm.len() > most {
            failed = Some("the clip is too long");
            break;
        }
        input.copy_within(used..pending, 0);
        pending -= used;
        if last && made == 0 && (used == 0 || pending == 0) {
            break;
        }
    }
    header.cbSrcLength = CHUNK as u32;
    header.cbDstLength = room;
    // SAFETY: unprepares the header prepared above, with its first lengths.
    unsafe { acmStreamUnprepareHeader(stream.0, &mut header, 0) };
    if let Some(why) = failed {
        return Err(why);
    }
    let samples = pcm.as_chunks::<2>().0.iter().map(|pair| i16::from_le_bytes(*pair)).collect();
    Ok(Clip { rate: frame.rate, channels: frame.channels, samples, kind: "MP3" })
}

/// `samples` at `volume` percent.
fn scaled(samples: &[i16], volume: u32) -> Vec<i16> {
    let volume = i32::try_from(volume.min(100)).unwrap_or(100);
    samples.iter().map(|&sample| (i32::from(sample) * volume / 100) as i16).collect()
}

/// Whether Phoenix's window is the one in front.
fn in_front() -> bool {
    let window = crate::window::handle();
    // SAFETY: only asks which window is in front.
    !window.is_null() && unsafe { GetForegroundWindow() } == window
}

fn testing() -> bool {
    std::env::var_os("PROTONCORD_TEST_INPUT").is_some()
}

/// What plays now: an ID, its plugin and what stops it.
struct Playing {
    id: u64,
    owner: u64,
    stop: Arc<AtomicBool>,
}

static PLAYING: Mutex<Vec<Playing>> = Mutex::new(Vec::new());
static NEXT: AtomicU64 = AtomicU64::new(1);
static LOGGED: AtomicBool = AtomicBool::new(false);

pub(crate) fn available() -> Result<(), String> {
    Ok(())
}

/// Plays a plugin's clip at `volume` percent.
pub(crate) fn play(owner: u64, bytes: &[u8], volume: u32, flags: u32) -> Status {
    if flags & SOUND_FOCUSED_ONLY != 0 && !in_front() {
        if testing() {
            log("sound", "INFO", "a clip was not played: Phoenix's window is not in front");
        }
        return OK;
    }
    match decode(bytes) {
        Ok(clip) => start(owner, Arc::new(clip), volume, "a clip"),
        Err(why) => {
            log("sound", "WARN", &format!("a plugin's clip was not played: {why}"));
            INVALID_ARGUMENT
        }
    }
}

/// Starts `clip` on a thread of its own; `what` names it in the log.
fn start(owner: u64, clip: Arc<Clip>, volume: u32, what: &'static str) -> Status {
    let stop = Arc::new(AtomicBool::new(false));
    let id = NEXT.fetch_add(1, Ordering::Relaxed);
    {
        let mut playing = PLAYING.lock().unwrap_or_else(PoisonError::into_inner);
        if playing.iter().filter(|playing| playing.owner == owner).count() >= MAX_SOUNDS_PLAYING {
            return CONFLICT;
        }
        playing.push(Playing { id, owner, stop: stop.clone() });
    }
    let spawned = std::thread::Builder::new().name("protoncord-sound".into()).spawn(move || {
        let result = output(&clip, volume, &stop);
        PLAYING.lock().unwrap_or_else(PoisonError::into_inner).retain(|playing| playing.id != id);
        match result {
            Ok(played) if testing() => log(
                "sound",
                "INFO",
                &format!(
                    "played {what}: {} ms of {} ms of {} ({} Hz, {} channel{}) at {}%",
                    played.0,
                    clip.milliseconds(),
                    clip.kind,
                    clip.rate,
                    clip.channels,
                    if clip.channels == 1 { "" } else { "s" },
                    played.1
                ),
            ),
            Ok(_) => {
                if !LOGGED.swap(true, Ordering::Relaxed) {
                    log("sound", "INFO", "a plugin played a sound; later ones are not logged");
                }
            }
            Err(why) => log("sound", "WARN", &format!("{what} was not played: {why}")),
        }
    });
    if spawned.is_err() {
        PLAYING.lock().unwrap_or_else(PoisonError::into_inner).retain(|playing| playing.id != id);
        return ERROR;
    }
    OK
}

/// Plays `clip` to the end, or until `stop`: how many milliseconds of it
/// played, at what volume.
fn output(clip: &Clip, volume: u32, stop: &AtomicBool) -> Result<(u64, u32), String> {
    let (mut volume, mut frames) = (volume.min(100), clip.frames());
    if testing() {
        volume = volume.min(TEST_VOLUME);
        frames = frames.min(clip.rate as usize * TEST_MILLISECONDS / 1000);
    }
    if volume == 0 {
        return Ok((0, 0));
    }
    let samples = scaled(&clip.samples[..frames * usize::from(clip.channels)], volume);
    let format = pcm_format(clip.rate, clip.channels);
    let mut device: HWAVEOUT = std::ptr::null_mut();
    // SAFETY: the format is complete; the device is closed below.
    let opened = unsafe { waveOutOpen(&mut device, WAVE_MAPPER, &format, 0, 0, CALLBACK_NULL) };
    if opened != 0 {
        return Err(format!("Windows has no sound output for it ({opened})"));
    }
    let mut header = WAVEHDR {
        lpData: samples.as_ptr().cast_mut().cast(),
        dwBufferLength: (samples.len() * 2) as u32,
        ..Default::default()
    };
    let size = size_of::<WAVEHDR>() as u32;
    // SAFETY: `samples` and `header` stay where they are until the header
    // is unprepared, which waits for the device to be done with them.
    let result = unsafe {
        if waveOutPrepareHeader(device, &mut header, size) != 0 {
            Err("Windows could not take the sound".to_owned())
        } else {
            let written = waveOutWrite(device, &mut header, size);
            let mut stopped = false;
            loop {
                if !stopped && (written != 0 || stop.load(Ordering::Relaxed)) {
                    waveOutReset(device);
                    stopped = true;
                }
                if waveOutUnprepareHeader(device, &mut header, size) != WAVERR_STILLPLAYING {
                    break;
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            if written != 0 { Err(format!("Windows could not play the sound ({written})")) } else { Ok(()) }
        }
    };
    // SAFETY: closes the device opened above.
    unsafe { waveOutClose(device) };
    result?;
    Ok((frames as u64 * 1000 / u64::from(clip.rate), volume))
}

/// Stops a plugin's clips.
pub(crate) fn stop(owner: u64) {
    for playing in PLAYING.lock().unwrap_or_else(PoisonError::into_inner).iter() {
        if playing.owner == owner {
            playing.stop.store(true, Ordering::Relaxed);
        }
    }
}

/// A plugin's key sounds: each clip with its kind and volume.
type KeySounds = Vec<(u32, Arc<Clip>, u32)>;

static KEY_SOUNDS: Mutex<Option<HashMap<u64, KeySounds>>> = Mutex::new(None);
/// The hook on Phoenix's UI thread's messages, once key sounds have one.
static KEY_HOOK: AtomicUsize = AtomicUsize::new(0);
static WIRING: AtomicBool = AtomicBool::new(false);
static RANDOM: AtomicU64 = AtomicU64::new(0);

pub(crate) fn add_key_sound(owner: u64, kind: u32, bytes: &[u8], volume: u32) -> Status {
    if kind > SOUND_KEY_ARROW {
        return INVALID_ARGUMENT;
    }
    let clip = match decode(bytes) {
        Ok(clip) if clip.milliseconds() <= u64::from(MAX_KEY_SOUND_MS) => clip,
        Ok(_) => {
            log("sound", "WARN", "a plugin's key sound is too long");
            return INVALID_ARGUMENT;
        }
        Err(why) => {
            log("sound", "WARN", &format!("a plugin's key sound cannot be used: {why}"));
            return INVALID_ARGUMENT;
        }
    };
    {
        let mut sounds = KEY_SOUNDS.lock().unwrap_or_else(PoisonError::into_inner);
        let own = sounds.get_or_insert_with(HashMap::new).entry(owner).or_default();
        if own.len() >= MAX_KEY_SOUNDS {
            return CONFLICT;
        }
        own.push((kind, Arc::new(clip), volume.min(100)));
    }
    wire_keys();
    OK
}

pub(crate) fn clear_key_sounds(owner: u64) {
    if let Some(sounds) = KEY_SOUNDS.lock().unwrap_or_else(PoisonError::into_inner).as_mut() {
        sounds.remove(&owner);
    }
}

pub(crate) fn revoke(owner: u64) {
    clear_key_sounds(owner);
    stop(owner);
}

const VK_BACK: usize = 0x08;
const VK_RETURN: usize = 0x0d;
const VK_SHIFT: usize = 0x10;
const VK_CONTROL: usize = 0x11;
const VK_MENU: usize = 0x12;
const VK_CAPITAL: usize = 0x14;
const VK_LEFT: usize = 0x25;
const VK_DOWN: usize = 0x28;
const VK_LWIN: usize = 0x5b;
const VK_RWIN: usize = 0x5c;

/// The kind of sound a key plays, or `None` for modifiers and media keys.
fn key_kind(key: usize) -> Option<u32> {
    Some(match key {
        VK_BACK => SOUND_KEY_BACKSPACE,
        VK_RETURN => SOUND_KEY_ENTER,
        VK_CAPITAL => SOUND_KEY_CAPS_LOCK,
        VK_LEFT..=VK_DOWN => SOUND_KEY_ARROW,
        VK_SHIFT | VK_CONTROL | VK_MENU | VK_LWIN | VK_RWIN => return None,
        // Left and right Shift, Ctrl and Alt; volume and media keys.
        0xa0..=0xa5 | 0xad..=0xb7 => return None,
        _ => SOUND_KEY_OTHER,
    })
}

/// The clips a plugin's sounds offer for a key of `kind`: its own, or for
/// Backspace and Enter, the other keys' when it has none of their own.
fn offered(sounds: &KeySounds, kind: u32) -> Vec<(Arc<Clip>, u32)> {
    let of = |wanted: u32| -> Vec<(Arc<Clip>, u32)> {
        sounds.iter().filter(|(kind, ..)| *kind == wanted).map(|(_, clip, volume)| (clip.clone(), *volume)).collect()
    };
    let own = of(kind);
    if own.is_empty() && matches!(kind, SOUND_KEY_BACKSPACE | SOUND_KEY_ENTER) { of(SOUND_KEY_OTHER) } else { own }
}

fn random(below: usize) -> usize {
    let mut state = RANDOM.load(Ordering::Relaxed);
    if state == 0 {
        state = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0x9e37_79b9_7f4a_7c15, |since| since.as_nanos() as u64)
            | 1;
    }
    state ^= state << 13;
    state ^= state >> 7;
    state ^= state << 17;
    RANDOM.store(state, Ordering::Relaxed);
    (state % below.max(1) as u64) as usize
}

fn key_pressed(key: usize) {
    let Some(kind) = key_kind(key) else { return };
    let chosen: Vec<(u64, Arc<Clip>, u32)> = {
        let sounds = KEY_SOUNDS.lock().unwrap_or_else(PoisonError::into_inner);
        let Some(sounds) = sounds.as_ref() else { return };
        sounds
            .iter()
            .filter_map(|(owner, sounds)| {
                let offered = offered(sounds, kind);
                let (clip, volume) = offered.get(random(offered.len()))?.clone();
                Some((*owner, clip, volume))
            })
            .collect()
    };
    let what = match kind {
        SOUND_KEY_BACKSPACE => "a key sound for Backspace",
        SOUND_KEY_ENTER => "a key sound for Enter",
        SOUND_KEY_CAPS_LOCK => "a key sound for Caps Lock",
        SOUND_KEY_ARROW => "a key sound for an arrow",
        _ => "a key sound for a key",
    };
    for (owner, clip, volume) in chosen {
        // Past the most at once, a key plays nothing.
        let _ = start(owner, clip, volume, what);
    }
}

/// Hooks the messages Phoenix's UI thread takes from its queue, from that
/// thread, once its window is there: a key reaches whichever of Phoenix's
/// windows has the focus, all of them on that thread.
fn wire_keys() {
    if KEY_HOOK.load(Ordering::Acquire) != 0 || WIRING.swap(true, Ordering::AcqRel) {
        return;
    }
    let _ = std::thread::Builder::new().name("protoncord-sound-keys".into()).spawn(|| {
        // Phoenix may not have its window yet when plugins start.
        for _ in 0..600 {
            if KEY_HOOK.load(Ordering::Acquire) != 0 {
                return;
            }
            let _ = crate::ui_thread::post(Box::new(|| {
                if KEY_HOOK.load(Ordering::Acquire) != 0 {
                    return;
                }
                // SAFETY: a hook on this thread's own messages; `key_hook`
                // passes each one on unchanged.
                let hook = unsafe { SetWindowsHookExW(WH_GETMESSAGE, Some(key_hook), std::ptr::null_mut(), GetCurrentThreadId()) };
                if hook.is_null() {
                    log("sound", "WARN", "key sounds could not hook Phoenix's UI thread");
                } else {
                    KEY_HOOK.store(hook as usize, Ordering::Release);
                    log("sound", "INFO", "key sounds hear the keys pressed in Phoenix's windows");
                }
            }));
            std::thread::sleep(Duration::from_millis(500));
        }
        log("sound", "WARN", "key sounds could not reach Phoenix's UI thread");
        WIRING.store(false, Ordering::Release);
    });
}

unsafe extern "system" fn key_hook(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    const WM_KEYDOWN: u32 = 0x0100;
    // Only a message taken from the queue, not one only looked at.
    if code >= 0 && wparam == PM_REMOVE as usize && lparam != 0 {
        // SAFETY: for WH_GETMESSAGE, `lparam` is the message taken.
        let message = unsafe { &*(lparam as *const MSG) };
        // A key held down repeats with bit 30 set: it plays once.
        if message.message == WM_KEYDOWN && message.lParam & (1 << 30) == 0 {
            let key = message.wParam;
            let _ = std::panic::catch_unwind(|| key_pressed(key));
        }
    }
    // SAFETY: passes the message on to any other hook.
    unsafe { CallNextHookEx(std::ptr::null_mut(), code, wparam, lparam) }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wav(tag: u16, channels: u16, rate: u32, bits: u16, data: &[u8]) -> Vec<u8> {
        let mut bytes = b"RIFF\0\0\0\0WAVE".to_vec();
        bytes.extend_from_slice(b"LIST\x03\0\0\0abc\0");
        bytes.extend_from_slice(b"fmt \x10\0\0\0");
        bytes.extend_from_slice(&tag.to_le_bytes());
        bytes.extend_from_slice(&channels.to_le_bytes());
        bytes.extend_from_slice(&rate.to_le_bytes());
        bytes.extend_from_slice(&(rate * u32::from(channels) * u32::from(bits / 8)).to_le_bytes());
        bytes.extend_from_slice(&(channels * bits / 8).to_le_bytes());
        bytes.extend_from_slice(&bits.to_le_bytes());
        bytes.extend_from_slice(b"data");
        bytes.extend_from_slice(&(data.len() as u32).to_le_bytes());
        bytes.extend_from_slice(data);
        bytes
    }

    #[test]
    fn wav_clips_of_each_sample_kind_become_16_bit_samples() {
        let clip = decode(&wav(1, 1, 8000, 16, &[0x00, 0x40, 0x00, 0xc0])).unwrap();
        assert_eq!((clip.rate, clip.channels, clip.kind), (8000, 1, "WAV"));
        assert_eq!(clip.samples, [0x4000, -0x4000]);
        let clip = decode(&wav(1, 1, 8000, 8, &[128, 255, 0])).unwrap();
        assert_eq!(clip.samples, [0, 127 << 8, -128 << 8]);
        let clip = decode(&wav(1, 1, 8000, 24, &[0x11, 0x00, 0x40])).unwrap();
        assert_eq!(clip.samples, [0x4000]);
        let float = [0.5f32.to_le_bytes(), (-2.0f32).to_le_bytes()].concat();
        let clip = decode(&wav(3, 1, 8000, 32, &float)).unwrap();
        assert_eq!(clip.samples, [16383, -32767]);
    }

    #[test]
    fn more_than_two_channels_keep_the_first_two() {
        let frame = [1u8, 0, 2, 0, 3, 0, 4, 0];
        let clip = decode(&wav(1, 4, 8000, 16, &[frame, frame].concat())).unwrap();
        assert_eq!(clip.channels, 2);
        assert_eq!(clip.samples, [1, 2, 1, 2]);
        assert_eq!(clip.frames(), 2);
    }

    #[test]
    fn clips_the_host_cannot_read_or_that_are_too_long_are_refused() {
        assert!(decode(b"RIFF\0\0\0\0WAVE").is_err());
        assert!(decode(&wav(2, 1, 8000, 16, &[0, 0])).is_err());
        assert!(decode(&wav(1, 1, 8000, 12, &[0, 0])).is_err());
        assert!(decode(&wav(1, 1, 8000, 16, &[])).is_err());
        assert!(decode(b"not audio at all").is_err());
        let long = vec![0u8; 8000 * 2 * (MAX_SOUND_SECONDS as usize + 1)];
        assert_eq!(decode(&wav(1, 1, 8000, 16, &long)), Err("the clip is too long"));
        // A truncated data chunk is read as far as it goes.
        let mut cut = wav(1, 1, 8000, 16, &[1, 0, 2, 0]);
        cut.truncate(cut.len() - 1);
        assert_eq!(decode(&cut).unwrap().samples, [1]);
    }

    /// An MPEG-1 layer III header: 128 kbit/s, 44.1 kHz, joint stereo.
    const HEADER: [u8; 4] = [0xff, 0xfb, 0x90, 0x44];

    #[test]
    fn mp3_frames_are_found_past_a_tag_and_checked_against_the_next() {
        let frame = frame_at(&HEADER).unwrap();
        assert_eq!(frame, Frame { version: 1, rate: 44_100, channels: 2, kilobits: 128, length: 417 });
        let mono = frame_at(&[0xff, 0xf3, 0x14, 0xc4]).unwrap();
        assert_eq!((mono.version, mono.rate, mono.channels, mono.kilobits), (2, 24_000, 1, 8));
        // Layer II, a free bitrate and a reserved rate are not read.
        assert!(frame_at(&[0xff, 0xfd, 0x90, 0x44]).is_none());
        assert!(frame_at(&[0xff, 0xfb, 0x00, 0x44]).is_none());
        assert!(frame_at(&[0xff, 0xfb, 0x9c, 0x44]).is_none());

        let mut body = vec![0u8; 417];
        body[..4].copy_from_slice(&HEADER);
        let mut file = b"ID3\x04\0\0\0\0\0\x05tag..".to_vec();
        // A false sync before the frames is passed over.
        file.extend_from_slice(&[0xff, 0xfb, 0x90, 0x44, 0]);
        let start = file.len();
        file.extend_from_slice(&body);
        file.extend_from_slice(&body);
        assert_eq!(first_frame(&file).map(|(at, _)| at), Some(start));
        assert!(first_frame(b"ID3\x04\0\0\0\0\0\x05tag..").is_none());
    }

    #[test]
    fn volume_scales_samples() {
        assert_eq!(scaled(&[1000, -1000, i16::MAX], 50), [500, -500, 16383]);
        assert_eq!(scaled(&[1000], 250), [1000]);
        assert_eq!(scaled(&[1000], 0), [0]);
    }

    #[test]
    fn keys_play_their_own_sounds_or_the_other_keys() {
        assert_eq!(key_kind(VK_BACK), Some(SOUND_KEY_BACKSPACE));
        assert_eq!(key_kind(0x41), Some(SOUND_KEY_OTHER));
        assert_eq!(key_kind(0x27), Some(SOUND_KEY_ARROW));
        assert_eq!(key_kind(VK_SHIFT), None);
        assert_eq!(key_kind(0xa2), None);
        assert_eq!(key_kind(0xb3), None);

        let clip = |rate| Arc::new(Clip { rate, channels: 1, samples: vec![0; 8], kind: "WAV" });
        let sounds: KeySounds = vec![(SOUND_KEY_OTHER, clip(8000), 40), (SOUND_KEY_CAPS_LOCK, clip(16000), 60)];
        let rates = |kind| offered(&sounds, kind).iter().map(|(clip, volume)| (clip.rate, *volume)).collect::<Vec<_>>();
        assert_eq!(rates(SOUND_KEY_BACKSPACE), [(8000, 40)]);
        assert_eq!(rates(SOUND_KEY_ENTER), [(8000, 40)]);
        assert_eq!(rates(SOUND_KEY_CAPS_LOCK), [(16000, 60)]);
        assert!(rates(SOUND_KEY_ARROW).is_empty());
        for _ in 0..100 {
            assert!(random(3) < 3);
        }
    }
}
