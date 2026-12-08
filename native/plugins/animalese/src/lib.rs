//! Animalese: Equicord's plugin of the same name for Phoenix. Reads each
//! short message sent to the conversation you have open in an Animal
//! Crossing voice: a clip a letter, pitched up and laid out on a fixed beat,
//! rising at the end of a question.
//!
//! The 30 letter clips are Equicord's own, fetched from its Equibored
//! repository in the voice chosen: high, med, low or lowest. Messages with links, longer ones and
//! bots' are left out, as in the original.

use protoncord_phoenix_api::{
    EVENT_MESSAGE_CREATE, Event, Host, LogLevel, PcStr, Plugin, Status, TaskHandle, event_bit, export_plugin,
    options::{Opt, Options},
};
use protonncord_plugin_kit::sounds::{Clips, Mono, Random, number, percent, read_wav, write_wav};
use serde_json::Value;
use std::{
    ffi::c_void,
    sync::{Arc, Mutex, PoisonError},
};

const OPTIONS: &[Opt] = &[
    Opt::section("Voice", ""),
    Opt::text("volume", "Volume", "From 0 to 100", "50"),
    Opt::text("speed", "Speed", "From 0.5 to 1.5", "1"),
    Opt::text("pitch", "Pitch", "From 0.75 to 1.5", "1"),
    Opt::choice("voice", "Voice", "", &["High", "Medium", "Low", "Lowest"], "High"),
    Opt::section("Messages", ""),
    Opt::text("length", "Longest message", "In characters", "50"),
    Opt::switch("own", "Your own messages", "", true),
];

/// The letter clips: `sound01` to `sound26` for a to z, then "sh", "th",
/// an unused one, and a comma or question mark.
const CLIPS: usize = 30;
const SH: usize = 27;
const TH: usize = 28;
const PAUSE: usize = 30;
/// Each letter's slot in the output, in seconds at speed 1, and the room
/// the output has for each.
const BEAT: f64 = 0.09;
const ROOM: f64 = 0.1;

/// The clips each letter of `text` plays, numbered from 1, as the original
/// reads it: "sh" and "th" are one sound each, a letter repeated plays once,
/// commas and question marks pause, and anything else is silent.
fn letters(text: &str) -> Vec<usize> {
    let lower: Vec<char> = text.to_lowercase().chars().collect();
    let mut sounds = Vec::new();
    let mut at = 0;
    while at < lower.len() {
        let character = lower[at];
        let next = lower.get(at + 1).copied();
        let previous = at.checked_sub(1).map(|before| lower[before]);
        if character == 's' && next == Some('h') {
            sounds.push(SH);
            at += 1;
        } else if character == 't' && next == Some('h') {
            sounds.push(TH);
            at += 1;
        } else if character == 'h' && matches!(previous, Some('s' | 't')) {
        } else if character == ',' || character == '?' {
            sounds.push(PAUSE);
        } else if Some(character) == previous {
        } else if character.is_ascii_lowercase() {
            sounds.push(character as usize - 'a' as usize + 1);
        }
        at += 1;
    }
    sounds
}

/// The voices Equibored has clips for.
const VOICES: [&str; 4] = ["high", "med", "low", "lowest"];

/// The voice a setting names, or the high one.
fn voice_named(text: &str) -> &'static str {
    let text = text.trim().to_ascii_lowercase();
    VOICES.into_iter().find(|voice| *voice == text || (text == "medium" && *voice == "med")).unwrap_or("high")
}

/// How the voice sounds.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Voice {
    speed: f64,
    pitch: f64,
}

/// Speaks `letters` with `clips` (index 0 is sound 1) at `rate`. Each letter
/// is its clip sped up about 2.8 times, `random` adding a little, more at
/// the end of a question, placed on a beat; the whole is then played
/// `pitch` times faster, as the original's playback rate.
fn speak(letters: &[usize], clips: &[Vec<f32>], rate: u32, voice: Voice, question: bool, random: &mut Random) -> Vec<f32> {
    let rate = f64::from(rate);
    let length = ((letters.len() as f64 * ROOM * rate) as usize).max(1);
    let mut output = vec![0f32; length];
    let beat = (rate * BEAT / voice.speed) as usize;
    let mut offset = 0;
    for (index, letter) in letters.iter().enumerate() {
        let Some(clip) = clips.get(letter - 1) else { continue };
        let mut shift = 2.8 * voice.pitch + random.unit() * 0.15;
        let tail = letters.len() as f64 * 0.8;
        if question && index as f64 >= tail {
            shift += (index as f64 - tail) / (letters.len() as f64 * 0.2) * 0.1 + 0.1;
        }
        for at in 0..(clip.len() as f64 / shift) as usize {
            let (from, to) = ((at as f64 * shift) as usize, offset + at);
            if from < clip.len() && to < output.len() {
                output[to] = clip[from];
            }
        }
        offset += beat;
    }
    let played = (output.len() as f64 / voice.pitch) as usize;
    (0..played).filter_map(|at| output.get((at as f64 * voice.pitch) as usize).copied()).collect()
}

/// Whether the message is read: short enough, without a link, not a bot's,
/// and the account's own only if those are read.
fn readable(text: &str, longest: usize, bot: bool, own: bool, read_own: bool) -> bool {
    !text.is_empty()
        && !bot
        && !(own && !read_own)
        && text.chars().count() <= longest
        && !text.contains("http://")
        && !text.contains("https://")
}

/// The letter clips decoded, with their voice and rate.
type Decoded = (&'static str, u32, Vec<Vec<f32>>);

struct Shared {
    host: Host,
    options: Options,
    clips: Clips,
    decoded: Mutex<Option<Decoded>>,
    random: Mutex<Random>,
}

impl Shared {
    /// The letter clips in the voice chosen, fetched once.
    fn letter_clips(&self) -> Result<(u32, Vec<Vec<f32>>), String> {
        let voice = voice_named(&self.options.text("voice"));
        if let Some((decoded, rate, clips)) = self.decoded.lock().unwrap_or_else(PoisonError::into_inner).as_ref()
            && *decoded == voice
        {
            return Ok((*rate, clips.clone()));
        }
        let mut rate = 0;
        let mut clips = Vec::with_capacity(CLIPS);
        for number in 1..=CLIPS {
            let path = format!("animalese/{voice}/sound{number:02}.wav");
            let Mono { rate: clip_rate, samples } =
                read_wav(&self.clips.get(&path)?).ok_or_else(|| format!("{path} is not WAV the plugin reads"))?;
            if rate != 0 && clip_rate != rate {
                return Err(format!("{path} has another rate"));
            }
            rate = clip_rate;
            clips.push(samples);
        }
        *self.decoded.lock().unwrap_or_else(PoisonError::into_inner) = Some((voice, rate, clips.clone()));
        Ok((rate, clips))
    }

    fn event(self: &Arc<Self>, event: &Event<'_>) {
        let open = self.host.navigation().ok().and_then(|navigation| navigation.current().ok().flatten());
        if open != Some(event.channel) {
            return;
        }
        let message: Value = serde_json::from_str(event.json).unwrap_or(Value::Null);
        let longest = number(&self.options.text("length"), 50.0, 1.0, 2000.0) as usize;
        let bot = message["author"]["bot"].as_bool() == Some(true);
        let own = event.account != 0 && event.user == event.account;
        if !readable(event.text, longest, bot, own, self.options.on("own")) {
            return;
        }
        let text = event.text.to_owned();
        let shared = Arc::clone(self);
        let _ = self.host.tasks().and_then(|tasks| tasks.spawn(move || shared.read_out(&text))).map(TaskHandle::detach);
    }

    fn read_out(&self, text: &str) {
        let letters = letters(text);
        if letters.is_empty() {
            return;
        }
        let (rate, clips) = match self.letter_clips() {
            Ok(clips) => clips,
            Err(why) => {
                self.host.log(LogLevel::WARN, &format!("no voice: {why}"));
                return;
            }
        };
        let voice = Voice {
            speed: number(&self.options.text("speed"), 1.0, 0.5, 1.5),
            pitch: number(&self.options.text("pitch"), 1.0, 0.75, 1.5),
        };
        let question = text.to_lowercase().ends_with('?');
        let samples = {
            let mut random = self.random.lock().unwrap_or_else(PoisonError::into_inner);
            speak(&letters, &clips, rate, voice, question, &mut random)
        };
        let Ok(sound) = self.host.sound() else { return };
        match sound.play(&write_wav(rate, &samples), percent(&self.options.text("volume"), 50), 0) {
            Ok(()) => self.host.log(LogLevel::INFO, &format!("read out {} letters", letters.len())),
            Err(status) => self.host.log(LogLevel::WARN, &format!("the voice did not play: status {status}")),
        }
    }
}

struct Animalese {
    shared: Arc<Shared>,
}

impl Plugin for Animalese {
    fn new(host: Host) -> Result<Self, Status> {
        Ok(Self {
            shared: Arc::new(Shared {
                host,
                options: Options::load(host, OPTIONS)?,
                clips: Clips::new(host),
                decoded: Mutex::default(),
                random: Mutex::default(),
            }),
        })
    }

    fn start(&mut self) -> Result<(), Status> {
        let shared = &self.shared;
        shared.options.publish("Animalese", "Reads short messages out in Animal Crossing voices.")?;
        let user = (&raw const self.shared).cast_mut().cast();
        // SAFETY: the plugin instance, and the Arc in it, outlive the
        // registration; the host drains events before dropping it.
        unsafe { shared.options.settings().set_handler(Some(on_setting), user)? };
        // The letters are fetched now, so the first message is read at once.
        let fetch = Arc::clone(shared);
        shared
            .host
            .tasks()?
            .spawn(move || {
                if let Err(why) = fetch.letter_clips() {
                    fetch.host.log(LogLevel::WARN, &format!("no voice yet: {why}"));
                }
            })?
            .detach();
        let events = Arc::clone(shared);
        shared.host.events()?.subscribe(event_bit(EVENT_MESSAGE_CREATE), move |event| events.event(event))
    }

    fn stop(&mut self) -> Result<(), Status> {
        if let Ok(events) = self.shared.host.events() {
            let _ = events.unsubscribe();
        }
        if let Ok(sound) = self.shared.host.sound() {
            let _ = sound.stop();
        }
        Ok(())
    }
}

unsafe extern "C" fn on_setting(user: *mut c_void, id: PcStr, _channel: u64, value: u8) {
    let _ = std::panic::catch_unwind(|| {
        // SAFETY: the user pointer is the plugin's `Arc<Shared>`.
        let shared = unsafe { &*user.cast::<Arc<Shared>>() };
        if let Ok(id) = unsafe { id.as_str() } {
            let _ = shared.options.handle(id, value);
        }
    });
}

export_plugin! {
    type: Animalese,
    id: "protonncord.animalese",
    name: "Animalese",
    version: "0.1.0",
    capabilities: ["events", "navigation", "sound", "net", "tasks", "settings", "storage"]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn letters_are_read_as_the_original_reads_them() {
        assert_eq!(letters("abc"), [1, 2, 3]);
        assert_eq!(letters("Shh, the hat?"), [SH, PAUSE, TH, 5, 8, 1, 20, PAUSE]);
        assert_eq!(letters("hello"), [8, 5, 12, 15]);
        assert_eq!(letters("123 !"), Vec::<usize>::new());
        assert_eq!(letters("aa a"), [1, 1]);
    }

    #[test]
    fn letters_fall_on_a_beat_and_the_pitch_shortens_the_whole() {
        let clips: Vec<Vec<f32>> = (1..=CLIPS).map(|number| vec![number as f32 / 100.0; 2800]).collect();
        let mut random = Random::new();
        let plain = Voice { speed: 1.0, pitch: 1.0 };
        let spoken = speak(&[1, 2], &clips, 1000, plain, false, &mut random);
        // Two letters have 0.2 s at 1000 Hz; the second starts 90 ms in.
        assert_eq!(spoken.len(), 200);
        assert_eq!(spoken[0], 0.01);
        assert_eq!(spoken[90], 0.02);
        // Each clip is about 2800 / 2.8 samples long, so the slot is full.
        assert_eq!(spoken[199], 0.02);
        let fast = speak(&[1, 2], &clips, 1000, Voice { speed: 1.0, pitch: 1.5 }, false, &mut random);
        assert_eq!(fast.len(), 133);
        let slow = speak(&[1], &clips, 1000, Voice { speed: 0.5, pitch: 1.0 }, true, &mut random);
        assert_eq!(slow.len(), 100);
    }

    #[test]
    fn voices_are_named_as_equibored_names_them() {
        assert_eq!(voice_named(" Low "), "low");
        assert_eq!(voice_named("medium"), "med");
        assert_eq!(voice_named("lowest"), "lowest");
        assert_eq!(voice_named("squeaky"), "high");
    }

    #[test]
    fn links_long_messages_and_bots_are_left_out() {
        assert!(readable("hello", 50, false, false, true));
        assert!(!readable("see https://example.com", 50, false, false, true));
        assert!(!readable(&"a".repeat(51), 50, false, false, true));
        assert!(!readable("hello", 50, true, false, true));
        assert!(!readable("hello", 50, false, true, false));
        assert!(readable("hello", 50, false, true, true));
        assert!(!readable("", 50, false, false, true));
    }
}
