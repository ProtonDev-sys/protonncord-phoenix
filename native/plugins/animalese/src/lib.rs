//! Animalese: Equicord's plugin of the same name for Phoenix. Reads each
//! short message sent to the conversation you have open in an Animal
//! Crossing voice: a clip a letter, pitched up and laid out on a fixed beat,
//! rising at the end of a question.
//!
//! The 30 letter clips are Equicord's own, fetched once from its Equibored
//! repository in the voice chosen: high, med, low or lowest. Messages with
//! links, longer ones and those of bots and people you blocked are left out.

use protoncord_phoenix_api::{
    EVENT_MESSAGE_CREATE, Event, Host, LogLevel, PcStr, Plugin, Status, TaskHandle, event_bit, export_plugin,
    options::{Opt, Options},
};
use protonncord_plugin_kit::{
    pings::blocked,
    sounds::{Clips, Mono, Random, number, percent, read_wav, write_wav},
};
use serde_json::Value;
use std::{
    ffi::c_void,
    sync::{
        Arc, Mutex, PoisonError,
        atomic::{AtomicBool, Ordering},
    },
};

const OPTIONS: &[Opt] = &[
    Opt::choice("voice", "Voice", "", &["High", "Medium", "Low", "Lowest"], "High"),
    Opt::slider("speed", "Speed", (0.5, 1.5, 0.05), "×", "1"),
    Opt::slider("pitch", "Pitch", (0.75, 1.5, 0.05), "×", "1"),
    Opt::slider("volume", "Volume", (0.0, 100.0, 1.0), "%", "50"),
    Opt::number("length", "Longest message (characters)", 1.0, 2000.0, "50"),
    Opt::switch("own", "Your own messages", "", true),
];

/// The letter clips: `sound01` to `sound26` for a to z, then "sh", "th",
/// an unused one, and a comma or question mark.
const CLIPS: usize = 30;
const SH: usize = 27;
const TH: usize = 28;
const PAUSE: usize = 30;
/// Read out when how the voice sounds is changed, to hear what it became.
const SAMPLE: &str = "Hello there";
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

/// Speaks `letters` with `clips` (index 0 is sound 1, and one no letter
/// needs is empty) at `rate`. Each letter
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

/// Whether a message's text is read out: short enough and without a link.
fn readable(text: &str, longest: usize) -> bool {
    !text.is_empty()
        && text.chars().nth(longest).is_none()
        && !text.contains("http://")
        && !text.contains("https://")
}

struct Shared {
    host: Host,
    options: Options,
    clips: Clips,
    random: Mutex<Random>,
    /// Whether the page says that the voice could not be fetched.
    told: AtomicBool,
}

impl Shared {
    /// The clips of `letters` in the voice chosen, and their rate. They are
    /// read from the disk each time: a voice whole is over a megabyte.
    fn letter_clips(&self, letters: &[usize]) -> Result<(u32, Vec<Vec<f32>>), String> {
        let voice = voice_named(&self.options.text("voice"));
        let mut rate = 0;
        let mut clips = vec![Vec::new(); CLIPS];
        for (at, clip) in clips.iter_mut().enumerate().filter(|(at, _)| letters.contains(&(at + 1))) {
            let path = format!("animalese/{voice}/sound{:02}.wav", at + 1);
            let Mono { rate: clip_rate, samples } =
                read_wav(&self.clips.get(&path)?).ok_or_else(|| format!("{path} is not WAV the plugin reads"))?;
            if rate != 0 && clip_rate != rate {
                return Err(format!("{path} has another rate"));
            }
            rate = clip_rate;
            *clip = samples;
        }
        Ok((rate, clips))
    }

    /// The same, and the page says when they cannot be had, until they can.
    fn voice(&self, letters: &[usize]) -> Option<(u32, Vec<Vec<f32>>)> {
        match self.letter_clips(letters) {
            Ok(clips) => {
                if self.told.swap(false, Ordering::AcqRel) {
                    self.options.set_notice("");
                }
                Some(clips)
            }
            Err(why) => {
                self.host.log(LogLevel::WARN, &format!("no voice: {why}"));
                self.told.store(true, Ordering::Release);
                self.options.set_notice("The voice could not be downloaded. The next message tries again.");
                None
            }
        }
    }

    fn event(self: &Arc<Self>, event: &Event<'_>) {
        let longest = number(&self.options.text("length"), 50.0, 1.0, 2000.0) as usize;
        let own = event.account != 0 && event.user == event.account;
        if !readable(event.text, longest) || (own && !self.options.on("own")) {
            return;
        }
        // Only the conversation open now.
        let open = self.host.navigation().ok().and_then(|navigation| navigation.current().ok().flatten());
        if open != Some(event.channel) {
            return;
        }
        let message: Value = serde_json::from_str(event.json).unwrap_or(Value::Null);
        if message["author"]["bot"].as_bool() == Some(true)
            || (!own && self.host.events().is_ok_and(|events| blocked(events, event.user)))
        {
            return;
        }
        let text = event.text.to_owned();
        self.spawn(move |shared| shared.read_out(&text));
    }

    fn spawn(self: &Arc<Self>, work: impl FnOnce(&Self) + Send + 'static) {
        let shared = Arc::clone(self);
        let _ = self.host.tasks().and_then(|tasks| tasks.spawn(move || work(&shared))).map(TaskHandle::detach);
    }

    fn read_out(&self, text: &str) {
        let letters = letters(text);
        if letters.is_empty() {
            return;
        }
        let Some((rate, clips)) = self.voice(&letters) else { return };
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
                random: Mutex::default(),
                told: AtomicBool::new(false),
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
        shared.spawn(|shared| _ = shared.voice(&Vec::from_iter(1..=CLIPS)));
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
        if let Ok(id) = unsafe { id.as_str() }
            && shared.options.handle(id, value) == Ok(true)
            && matches!(id, "voice" | "speed" | "pitch" | "volume")
        {
            shared.spawn(|shared| shared.read_out(SAMPLE));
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
    fn links_and_long_messages_are_left_out() {
        assert!(readable("hello", 50));
        assert!(!readable("see https://example.com", 50));
        assert!(readable(&"é".repeat(50), 50));
        assert!(!readable(&"é".repeat(51), 50));
        assert!(!readable("", 50));
    }

    #[test]
    fn a_letter_without_its_clip_is_silent() {
        let mut clips = vec![Vec::new(); CLIPS];
        clips[0] = vec![0.5; 2800];
        let spoken = speak(&[2, 1], &clips, 1000, Voice { speed: 1.0, pitch: 1.0 }, false, &mut Random::new());
        assert_eq!((spoken[0], spoken[90]), (0.0, 0.5));
    }
}
