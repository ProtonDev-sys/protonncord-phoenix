//! Jumpscare: Equicord's plugin of the same name for Phoenix. Opening a
//! channel has a small chance (1 in 1000 at first) of a jumpscare: the
//! troll face grows over the whole window and shrinks away in 0.7 seconds
//! while its song plays, as in Geometry Dash Mega Hack.
//!
//! The face and the song are Equicord's own, fetched from its Equibored
//! repository once the plugin starts. The face is a GIF; the frames shown
//! in the 0.7 seconds are read and given to the host as pixels.

use protoncord_phoenix_api::{
    Drawing, Host, LogLevel, PcStr, Placement, Plugin, Request, Status, TaskHandle, TimerAction, export_plugin,
    options::{Opt, Options, Row},
};
use protonncord_plugin_kit::{
    gif,
    sounds::{Clips, Random, percent},
};
use std::{
    ffi::c_void,
    sync::{Arc, Mutex, PoisonError},
    time::{Duration, Instant},
};

const TITLE: &str = "Jumpscare";
const DESCRIPTION: &str = "A small chance of a jumpscare whenever you open a channel.";
const OPTIONS: &[Opt] = &[
    Opt::section("Scare", ""),
    Opt::text("chance", "Chance", "1 in this many channels opened", "1000"),
    Opt::text("volume", "Volume", "From 0 to 100", "100"),
];

const FACE: &str = "https://raw.githubusercontent.com/Equicord/Equibored/main/icons/jumpscare/troll.gif";
const SONG: &str = "jumpscare/trollolol.mp3";
/// The largest face fetched.
const MOST_FACE: usize = 8 << 20;
/// How long the scare is on the window, and when it is at its biggest.
const LENGTH: f32 = 0.7;
const PEAK: f32 = 0.56;
/// How often the scare is drawn.
const TICK: Duration = Duration::from_millis(16);
const SURFACE: &str = "scare";

/// CSS's `ease`, `cubic-bezier(0.25, 0.1, 0.25, 1)`, at `x` from 0 to 1.
fn ease(x: f32) -> f32 {
    if x <= 0.0 || x >= 1.0 {
        return x.clamp(0.0, 1.0);
    }
    let (x1, y1, x2, y2) = (0.25f32, 0.1f32, 0.25f32, 1.0f32);
    let bezier = |t: f32, a: f32, b: f32| 3.0 * (1.0 - t) * (1.0 - t) * t * a + 3.0 * (1.0 - t) * t * t * b + t * t * t;
    // The curve's t for `x`, by halving: x grows with t.
    let (mut low, mut high) = (0.0f32, 1.0f32);
    for _ in 0..24 {
        let middle = (low + high) / 2.0;
        if bezier(middle, x1, x2) < x {
            low = middle;
        } else {
            high = middle;
        }
    }
    bezier((low + high) / 2.0, y1, y2)
}

/// The scare's size and opacity, 0 to 1 each, `elapsed` seconds in: Equicord's
/// keyframes, from nothing to the whole window at 80% and back to nothing.
fn keyframe(elapsed: f32) -> (f32, f32) {
    if elapsed < PEAK {
        let eased = ease(elapsed / PEAK);
        (eased, eased)
    } else {
        let eased = ease((elapsed - PEAK) / (LENGTH - PEAK));
        (1.0 - eased, 1.0 - eased)
    }
}

/// The face's frames as the host has them, with when each one ends.
struct Face {
    frames: Vec<(u32, f32)>,
    width: f32,
    height: f32,
}

impl Face {
    fn at(&self, elapsed: f32) -> u32 {
        self.frames.iter().find(|(_, end)| elapsed < *end).or(self.frames.last()).map_or(0, |(id, _)| *id)
    }
}

/// One scare drawn over a window of `width` by `height`, `elapsed` seconds
/// in: a black box with the face in it, as big as it fits.
fn drawing(face: &Face, width: f32, height: f32, elapsed: f32) -> Drawing {
    let (scale, opacity) = keyframe(elapsed);
    let (box_width, box_height) = (width * scale, height * scale);
    let (left, top) = ((width - box_width) / 2.0, (height - box_height) / 2.0);
    let mut drawing = Drawing::new();
    if scale <= 0.0 {
        return drawing;
    }
    drawing.rect(left, top, box_width, box_height, 0.0, "#000000").opacity(opacity);
    let fit = (box_width / face.width).min(box_height / face.height);
    let (face_width, face_height) = (face.width * fit, face.height * fit);
    drawing
        .image(
            face.at(elapsed),
            left + (box_width - face_width) / 2.0,
            top + (box_height - face_height) / 2.0,
            face_width,
            face_height,
        )
        .opacity(opacity);
    drawing
}

struct State {
    face: Option<Face>,
    song: Option<Arc<Vec<u8>>>,
    /// The scare on the window now, with when it started.
    scaring: Option<(Instant, TaskHandle)>,
    random: Random,
}

struct Shared {
    host: Host,
    options: Options,
    clips: Clips,
    state: Mutex<State>,
}

impl Shared {
    /// Fetches the face and the song once.
    fn fetch(&self) {
        let song = match self.clips.get(SONG) {
            Ok(song) => Some(song),
            Err(why) => {
                self.host.log(LogLevel::WARN, &format!("the song could not be fetched: {why}"));
                None
            }
        };
        let face = self.fetch_face();
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        state.song = song;
        if let Some(face) = face {
            self.host.log(LogLevel::INFO, &format!("the scare is ready: {} frames of the face", face.frames.len()));
            state.face = Some(face);
        }
    }

    fn fetch_face(&self) -> Option<Face> {
        let request = Request { max_response: MOST_FACE, timeout: Duration::from_secs(30), ..Request::get(FACE) };
        let bytes = match self.host.net().and_then(|net| net.request(&request)) {
            Ok((200, bytes)) => bytes,
            Ok((status, _)) => {
                self.host.log(LogLevel::WARN, &format!("the face could not be fetched: HTTP {status}"));
                return None;
            }
            Err(status) => {
                self.host.log(LogLevel::WARN, &format!("the face could not be fetched: status {status}"));
                return None;
            }
        };
        // Only the frames shown in the scare's 0.7 seconds, and a few
        // more in case the GIF is quicker.
        let Some(read) = gif::decode(&bytes, 40) else {
            self.host.log(LogLevel::WARN, "the face is not a GIF that could be read");
            return None;
        };
        let overlay = self.host.overlay().ok()?;
        let mut frames = Vec::new();
        let mut end = 0.0;
        for frame in read.frames {
            if end > LENGTH {
                break;
            }
            end += frame.delay as f32 / 1000.0;
            match overlay.add_rgba(&frame.rgba, read.width, read.height) {
                Ok(id) => frames.push((id, end)),
                Err(status) => {
                    self.host.log(LogLevel::WARN, &format!("the host did not take a frame of the face: status {status}"));
                    break;
                }
            }
        }
        (!frames.is_empty()).then(|| Face { frames, width: read.width as f32, height: read.height as f32 })
    }

    /// A channel was opened: maybe a scare.
    fn opened(self: &Arc<Self>, channel: u64) {
        if channel == 0 {
            return;
        }
        let chance = whole(&self.options.text("chance"), 1000);
        let roll = self.state.lock().unwrap_or_else(PoisonError::into_inner).random.unit();
        if roll * chance as f64 >= 1.0 {
            return;
        }
        self.scare();
    }

    fn scare(self: &Arc<Self>) {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        if state.scaring.is_some() {
            return;
        }
        let Some(face) = &state.face else {
            drop(state);
            self.host.log(LogLevel::INFO, "a scare was due, but the face is not here yet");
            return;
        };
        let Ok(overlay) = self.host.overlay() else { return };
        let Ok(window) = overlay.window() else { return };
        if overlay.show(SURFACE, &Placement::whole_window()).is_err() {
            return;
        }
        let _ = overlay.draw(SURFACE, &drawing(face, window.width, window.height, 0.0));
        if let Some(song) = &state.song
            && let Ok(sound) = self.host.sound()
            && let Err(status) = sound.play(song, percent(&self.options.text("volume"), 100), 0)
        {
            self.host.log(LogLevel::WARN, &format!("the song did not play: status {status}"));
        }
        let shared = Arc::clone(self);
        let Ok(timer) = self.host.tasks().and_then(|tasks| tasks.every(TICK, TICK, move || shared.tick())) else {
            let _ = overlay.hide(SURFACE);
            return;
        };
        state.scaring = Some((Instant::now(), timer));
        drop(state);
        self.host.log(LogLevel::INFO, "jumpscared");
    }

    fn tick(&self) -> TimerAction {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let Some((started, _)) = &state.scaring else { return TimerAction::Stop };
        let elapsed = started.elapsed().as_secs_f32();
        let Ok(overlay) = self.host.overlay() else { return TimerAction::Stop };
        if elapsed >= LENGTH {
            let _ = overlay.hide(SURFACE);
            // The timer ends by its answer; its handle is let go, not
            // cancelled from inside it.
            if let Some((_, timer)) = state.scaring.take() {
                timer.detach();
            }
            return TimerAction::Stop;
        }
        let (Some(face), Ok(window)) = (&state.face, overlay.window()) else { return TimerAction::Continue };
        let _ = overlay.draw(SURFACE, &drawing(face, window.width, window.height, elapsed));
        TimerAction::Continue
    }
}

/// A whole number of at least 1 from a setting's text, or `default`.
fn whole(text: &str, default: u64) -> u64 {
    text.trim().parse::<u64>().ok().filter(|&number| number >= 1).unwrap_or(default)
}

struct Jumpscare {
    shared: Arc<Shared>,
}

impl Plugin for Jumpscare {
    fn new(host: Host) -> Result<Self, Status> {
        let options = Options::load(host, OPTIONS)?;
        let state = Mutex::new(State { face: None, song: None, scaring: None, random: Random::new() });
        Ok(Self { shared: Arc::new(Shared { host, options, clips: Clips::new(host), state }) })
    }

    fn start(&mut self) -> Result<(), Status> {
        let shared = &self.shared;
        shared.options.publish(TITLE, DESCRIPTION)?;
        shared.options.set_extra(vec![Row::Button {
            id: "try".into(),
            title: "Try it".into(),
            subtitle: "The scare, now".into(),
            label: "Show".into(),
        }])?;
        let user = (&raw const self.shared).cast_mut().cast();
        // SAFETY: the plugin instance, and the Arc in it, outlive the
        // registration; the host drains events before dropping it.
        unsafe { shared.options.settings().set_handler(Some(on_setting), user)? };
        let fetching = Arc::clone(shared);
        shared.host.tasks()?.spawn(move || fetching.fetch())?.detach();
        let opened = Arc::clone(shared);
        shared.host.navigation()?.watch(move |channel| opened.opened(channel))?;
        Ok(())
    }

    fn stop(&mut self) -> Result<(), Status> {
        let scaring = self.shared.state.lock().unwrap_or_else(PoisonError::into_inner).scaring.take();
        if let Some((_, timer)) = scaring {
            let _ = timer.cancel();
            if let Ok(overlay) = self.shared.host.overlay() {
                let _ = overlay.hide(SURFACE);
            }
        }
        Ok(())
    }
}

unsafe extern "C" fn on_setting(user: *mut c_void, id: PcStr, _channel: u64, value: u8) {
    let _ = std::panic::catch_unwind(|| {
        // SAFETY: the user pointer is the plugin's `Arc<Shared>`.
        let shared = unsafe { &*user.cast::<Arc<Shared>>() };
        let Ok(id) = (unsafe { id.as_str() }) else { return };
        if id == "try" {
            shared.scare();
            return;
        }
        let _ = shared.options.handle(id, value);
    });
}

export_plugin! {
    type: Jumpscare,
    id: "protonncord.jumpscare",
    name: "Jumpscare",
    version: "0.1.0",
    capabilities: ["overlay", "navigation", "sound", "net", "tasks", "settings", "storage", "desktop"]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_scare_grows_then_shrinks() {
        assert_eq!(keyframe(0.0), (0.0, 0.0));
        let (peak, opaque) = keyframe(PEAK);
        assert!((peak - 1.0).abs() < 0.01 && (opaque - 1.0).abs() < 0.01);
        assert!(keyframe(0.3).0 > keyframe(0.1).0);
        assert!(keyframe(0.65).0 < keyframe(0.6).0);
        assert!(keyframe(LENGTH).0.abs() < 0.01);
        assert!((ease(0.5) - 0.8024).abs() < 0.01, "CSS's ease at the middle");
    }

    #[test]
    fn the_face_is_fitted_in_the_box_and_framed_by_time() {
        let face = Face { frames: vec![(1, 0.05), (2, 0.1)], width: 100.0, height: 100.0 };
        assert_eq!((face.at(0.0), face.at(0.07), face.at(0.5)), (1, 2, 2));
        let json = drawing(&face, 400.0, 200.0, PEAK).json();
        // The face is as tall as the window and in its middle.
        assert!(json.contains(r#""image":2"#), "{json}");
        assert!(json.contains("[100,0,200,200]") || json.contains("[100,0,199.99"), "{json}");
        assert!(drawing(&face, 400.0, 200.0, 0.0).is_empty());
    }

    #[test]
    fn a_chance_is_a_whole_number() {
        assert_eq!(whole("50", 1000), 50);
        assert_eq!(whole("0", 1000), 1000);
        assert_eq!(whole("x", 1000), 1000);
    }
}
