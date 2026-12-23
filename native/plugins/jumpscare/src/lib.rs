//! Jumpscare: Equicord's plugin of the same name for Phoenix. Opening a
//! channel has a small chance (1 in 1000 at first) of a jumpscare: the
//! troll face grows over the whole window and shrinks away in 0.7 seconds
//! while its song plays, as in Geometry Dash Mega Hack.
//!
//! The face and the song are Equicord's own, fetched once from its Equibored
//! repository. The face is a GIF; the frames shown in the 0.7 seconds are
//! read when a scare is due, given to the host as pixels and taken back
//! after it: they are many megabytes, and may not be needed for weeks.

use protoncord_phoenix_api::{
    Drawing, Host, LogLevel, Overlay, PcStr, Placement, Plugin, Status, TaskHandle, TimerAction, export_plugin,
    options::{Opt, Options, Row},
};
use protonncord_plugin_kit::{
    gif,
    sounds::{Clips, Random, percent},
};
use std::{
    ffi::c_void,
    sync::{Arc, Mutex, MutexGuard, PoisonError},

    time::{Duration, Instant},
};

const TITLE: &str = "Jumpscare";
const DESCRIPTION: &str = "A small chance of a jumpscare whenever you open a channel.";
const OPTIONS: &[Opt] = &[
    Opt::number("chance", "One in this many channels", 1.0, 1_000_000.0, "1000"),
    Opt::slider("volume", "Volume", (0.0, 100.0, 1.0), "%", "100"),
];

const FACE: &str = "https://raw.githubusercontent.com/Equicord/Equibored/main/icons/jumpscare/troll.gif";
const FACE_NAME: &str = "troll.gif";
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

/// A scare on the window.
struct Scare {
    face: Face,
    started: Instant,
    timer: TaskHandle,
}

struct State {
    /// A scare is on the window or being made ready.
    busy: bool,
    scaring: Option<Scare>,
    random: Random,
    /// The page says that the face could not be fetched.
    told: bool,
}

struct Shared {
    host: Host,
    options: Options,
    clips: Clips,
    state: Mutex<State>,
}

impl Shared {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn spawn(self: &Arc<Self>, work: impl FnOnce(&Arc<Self>) + Send + 'static) -> bool {
        let shared = Arc::clone(self);
        self.host.tasks().and_then(|tasks| tasks.spawn(move || work(&shared))).map(TaskHandle::detach).is_ok()
    }

    /// The face's GIF and the song, fetched the first time. A scare without
    /// its song is still one.
    fn fetch(&self) -> Result<(Vec<u8>, Option<Vec<u8>>), String> {
        let face = self.clips.file(FACE_NAME, FACE, MOST_FACE, |bytes| bytes.starts_with(b"GIF8"))?;
        let song = self.clips.get(SONG).inspect_err(|why| self.host.log(LogLevel::WARN, &format!("no song: {why}"))).ok();
        Ok((face, song))
    }

    /// Gives the host the face's frames.
    fn frames(&self, overlay: Overlay, gif: &[u8]) -> Option<Face> {
        // Only the frames shown in the scare's 0.7 seconds, and a few
        // more in case the GIF is quicker.
        let Some(read) = gif::decode(gif, 40) else {
            self.host.log(LogLevel::WARN, "the face is not a GIF that could be read");
            return None;
        };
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
        (!frames.is_empty()).then_some(Face { frames, width: read.width as f32, height: read.height as f32 })
    }

    /// A channel was opened: maybe a scare.
    fn opened(self: &Arc<Self>, channel: u64) {
        if channel == 0 {
            return;
        }
        let chance = whole(&self.options.text("chance"), 1000);
        let roll = self.state().random.unit();
        if roll * chance as f64 >= 1.0 {
            return;
        }
        self.scare();
    }

    fn scare(self: &Arc<Self>) {
        if std::mem::replace(&mut self.state().busy, true) {
            return;
        }
        let spawned = self.spawn(|shared| {
            if !shared.show() {
                shared.state().busy = false;
            }
        });
        if !spawned {
            self.state().busy = false;
        }
    }

    /// Puts a scare on the window. `false` when none could be.
    fn show(self: &Arc<Self>) -> bool {
        let (gif, song) = match self.fetch() {
            Ok(fetched) => fetched,
            Err(why) => {
                self.host.log(LogLevel::WARN, &format!("no scare: {why}"));
                self.state().told = true;
                self.options.set_notice("The face could not be downloaded. Try again later.");
                return false;
            }
        };
        let told = std::mem::take(&mut self.state().told);
        if told {
            self.options.set_notice("");
        }
        let Ok(overlay) = self.host.overlay() else { return false };
        let Ok(window) = overlay.window() else { return false };
        let Some(face) = self.frames(overlay, &gif) else { return false };
        drop(gif);
        if overlay.show(SURFACE, &Placement::whole_window()).is_err() {
            clear(overlay, &face);
            return false;
        }
        let _ = overlay.draw(SURFACE, &drawing(&face, window.width, window.height, 0.0));
        if let Some(song) = song
            && let Ok(sound) = self.host.sound()
            && let Err(status) = sound.play(&song, percent(&self.options.text("volume"), 100), 0)
        {
            self.host.log(LogLevel::WARN, &format!("the song did not play: status {status}"));
        }
        // The state is held until the timer is in it: its first tick waits.
        let mut state = self.state();
        let shared = Arc::clone(self);
        let Ok(timer) = self.host.tasks().and_then(|tasks| tasks.every(TICK, TICK, move || shared.tick())) else {
            drop(state);
            clear(overlay, &face);
            return false;
        };
        state.scaring = Some(Scare { face, started: Instant::now(), timer });
        drop(state);
        self.host.log(LogLevel::INFO, "jumpscared");
        true
    }

    fn tick(&self) -> TimerAction {
        let mut state = self.state();
        let Some(scare) = &state.scaring else { return TimerAction::Stop };
        let Ok(overlay) = self.host.overlay() else { return TimerAction::Stop };
        let elapsed = scare.started.elapsed().as_secs_f32();
        if elapsed < LENGTH {
            if let Ok(window) = overlay.window() {
                let _ = overlay.draw(SURFACE, &drawing(&scare.face, window.width, window.height, elapsed));
            }
            return TimerAction::Continue;
        }
        let ended = state.scaring.take();
        drop(state);
        if let Some(scare) = ended {
            clear(overlay, &scare.face);
            // The timer ends by its answer; its handle is let go, not
            // cancelled from inside it.
            scare.timer.detach();
        }
        self.state().busy = false;
        TimerAction::Stop
    }
}

/// Takes a scare off the window, and its frames back from the host.
fn clear(overlay: Overlay, face: &Face) {
    let _ = overlay.hide(SURFACE);
    for (id, _) in &face.frames {
        let _ = overlay.remove_image(*id);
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
        let state = Mutex::new(State { busy: false, scaring: None, random: Random::new(), told: false });

        Ok(Self { shared: Arc::new(Shared { host, options, clips: Clips::new(host), state }) })
    }

    fn start(&mut self) -> Result<(), Status> {
        let shared = &self.shared;
        shared.options.publish(TITLE, DESCRIPTION)?;
        shared.options.set_extra(vec![Row::Button {
            id: "try".into(),
            title: "Try it".into(),
            subtitle: String::new(),
            label: "Show".into(),
        }])?;
        let user = (&raw const self.shared).cast_mut().cast();
        // SAFETY: the plugin instance, and the Arc in it, outlive the
        // registration; the host drains events before dropping it.
        unsafe { shared.options.settings().set_handler(Some(on_setting), user)? };
        // The first scare is not kept waiting for the network.
        shared.spawn(|shared| match shared.fetch() {
            Ok(_) => shared.host.log(LogLevel::INFO, "the scare is ready"),
            Err(why) => shared.host.log(LogLevel::WARN, &format!("no scare yet: {why}")),
        });
        let opened = Arc::clone(shared);
        shared.host.navigation()?.watch(move |channel| opened.opened(channel))?;
        Ok(())
    }

    fn stop(&mut self) -> Result<(), Status> {
        let scaring = self.shared.state().scaring.take();
        if let Some(scare) = scaring {
            // Dropped, the timer is cancelled.
            drop(scare.timer);
            if let Ok(overlay) = self.shared.host.overlay() {
                clear(overlay, &scare.face);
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
    capabilities: ["overlay", "navigation", "sound", "net", "tasks", "settings", "storage"]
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
