//! CursorBuddy: Equicord's plugin of the same name for Phoenix. A pet
//! follows the mouse over Phoenix's window: Oneko the cat, who naps and
//! scratches when it catches up, or the Fatass Horse, who wanders off when
//! the mouse is left alone. Each is a small surface over the window that
//! clicks go through.
//!
//! The sprites are the ones Equicord uses, fetched once from their own
//! repositories at the same commits and kept in the plugin's folder. The
//! horse's window shake is left out: a plugin does not move Phoenix's
//! window.

use protoncord_phoenix_api::{
    Drawing, Host, LogLevel, PcStr, Placement, Plugin, Request, Spot, Status, TaskHandle, TimerAction, export_plugin,
    options::{Opt, Options},
};
use protonncord_plugin_kit::{gif, sounds::Random};
use std::{
    ffi::c_void,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    time::{Duration, Instant},
};

const TITLE: &str = "CursorBuddy";
const DESCRIPTION: &str = "A pet that follows your mouse over Phoenix's window.";
const ONEKO_NAME: &str = "Oneko";
const HORSE_NAME: &str = "Fatass Horse";
/// How long a step of the pet takes.
const STEP: Duration = Duration::from_millis(42);
/// How often a pet that sleeps looks whether the mouse moves again.
const LOOK: Duration = Duration::from_millis(500);
/// How long the mouse is still before the pet sleeps: with Phoenix in front,
/// and with another window there.
const SLEEPS_IN_FRONT: Duration = Duration::from_secs(300);
const SLEEPS_BEHIND: Duration = Duration::from_secs(60);
/// How long after the sprites could not be fetched to try again.
const RETRY: Duration = Duration::from_secs(60);
const OPTIONS: &[Opt] = &[
    Opt::choice("horse", "Pet", "", &[ONEKO_NAME, HORSE_NAME], ONEKO_NAME),
    Opt::slider("speed", "Speed", (1.0, 40.0, 1.0), "", "10"),
    Opt::only("horse", ONEKO_NAME),
    Opt::colour("fur", "Fur", "", "#ffffff"),
    Opt::colour("outline", "Outline", "", "#000000"),
    Opt::only("horse", HORSE_NAME),
    Opt::slider("size", "Size", (40.0, 320.0, 10.0), "px", "120"),
    Opt::switch("fade", "Fade near the mouse", "", true),
    Opt::switch("roam", "Roam when the mouse is still", "", true),
];

const ONEKO: &str = "https://raw.githubusercontent.com/adryd325/oneko.js/5281d057c4ea9bd4f6f997ee96ba30491aed16c0/oneko.gif";
const HORSE: &str = "https://raw.githubusercontent.com/nexpid/fatass-horse/08bc4042750d5f995c55327f7b6c6710158f5263/sheet.png";
const SURFACE: &str = "buddy";
/// Oneko's sprites are 32 pixels square; the horse's sheet is 9 by 8
/// cells.
const CAT: f32 = 32.0;
const HORSE_COLUMNS: f32 = 9.0;
const HORSE_ROWS: f32 = 8.0;
const HORSE_SHEET: (f32, f32) = (1440.0, 1280.0);
/// Where a pet first is.
const START: (f32, f32) = (32.0, 32.0);

/// `#rrggbb` as its three bytes.
fn rgb(text: &str) -> Option<[u8; 3]> {
    let hex = text.trim().strip_prefix('#').unwrap_or(text.trim());
    if hex.len() != 6 || !hex.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return None;
    }
    let byte = |at: usize| u8::from_str_radix(&hex[at..at + 2], 16).ok();
    Some([byte(0)?, byte(2)?, byte(4)?])
}

/// Oneko recoloured as Equicord does: pure white is the fur, pure black
/// the outline.
fn recolour(rgba: &mut [u8], fur: [u8; 3], outline: [u8; 3]) {
    for pixel in rgba.as_chunks_mut::<4>().0 {
        if pixel[..3] == [255, 255, 255] {
            pixel[..3].copy_from_slice(&fur);
        } else if pixel[..3] == [0, 0, 0] {
            pixel[..3].copy_from_slice(&outline);
        }
    }
}

/// Oneko's sprites by name, as offsets in the sheet (in sprites, negative
/// as Equicord writes them).
fn cat_sprites(name: &str) -> &'static [(i32, i32)] {
    match name {
        "alert" => &[(-7, -3)],
        "scratchSelf" => &[(-5, 0), (-6, 0), (-7, 0)],
        "scratchWallN" => &[(0, 0), (0, -1)],
        "scratchWallS" => &[(-7, -1), (-6, -2)],
        "scratchWallE" => &[(-2, -2), (-2, -3)],
        "scratchWallW" => &[(-4, 0), (-4, -1)],
        "tired" => &[(-3, -2)],
        "sleeping" => &[(-2, 0), (-2, -1)],
        "N" => &[(-1, -2), (-1, -3)],
        "NE" => &[(0, -2), (0, -3)],
        "E" => &[(-3, 0), (-3, -1)],
        "SE" => &[(-5, -1), (-5, -2)],
        "S" => &[(-6, -3), (-7, -2)],
        "SW" => &[(-5, -3), (-6, -1)],
        "W" => &[(-4, -2), (-4, -3)],
        "NW" => &[(-1, 0), (-1, -1)],
        _ => &[(-3, -3)],
    }
}

/// Oneko: oneko.js's cat, a step at a time.
#[derive(Clone, Debug, PartialEq)]
struct Cat {
    x: f32,
    y: f32,
    frames: u32,
    idle_time: u32,
    idle: Option<&'static str>,
    idle_frame: u32,
    /// The sprite shown, in the sheet's pixels.
    sprite: (f32, f32),
}

impl Cat {
    fn at((x, y): (f32, f32)) -> Self {
        Self { x, y, frames: 0, idle_time: 0, idle: None, idle_frame: 0, sprite: (3.0 * CAT, 3.0 * CAT) }
    }

    fn show(&mut self, name: &str, frame: u32) {
        let sprites = cat_sprites(name);
        let (x, y) = sprites[frame as usize % sprites.len()];
        self.sprite = (-x as f32 * CAT, -y as f32 * CAT);
    }

    /// Lies down to sleep until the mouse moves.
    fn sleep(&mut self) {
        (self.idle, self.idle_frame) = (Some("sleeping"), 8);
        self.show("sleeping", self.idle_frame / 4);
    }

    fn rest(&mut self, (width, height): (f32, f32), random: &mut Random) {
        self.idle_time += 1;
        if self.idle_time > 10 && (random.unit() * 200.0) as u32 == 0 && self.idle.is_none() {
            let mut choices = vec!["sleeping", "scratchSelf"];
            if self.x < 32.0 {
                choices.push("scratchWallW");
            }
            if self.y < 32.0 {
                choices.push("scratchWallN");
            }
            if self.x > width - 32.0 {
                choices.push("scratchWallE");
            }
            if self.y > height - 32.0 {
                choices.push("scratchWallS");
            }
            self.idle = Some(choices[(random.unit() * choices.len() as f64) as usize % choices.len()]);
        }
        match self.idle {
            Some("sleeping") => {
                if self.idle_frame < 8 {
                    self.show("tired", 0);
                } else {
                    self.show("sleeping", self.idle_frame / 4);
                }
                if self.idle_frame > 192 {
                    (self.idle, self.idle_frame) = (None, 0);
                    return;
                }
            }
            Some(name) => {
                self.show(name, self.idle_frame);
                if self.idle_frame > 9 {
                    (self.idle, self.idle_frame) = (None, 0);
                    return;
                }
            }
            None => {
                self.show("idle", 0);
                return;
            }
        }
        self.idle_frame += 1;
    }

    /// One step toward the mouse at `mouse` in a window of `size`.
    fn step(&mut self, mouse: (f32, f32), speed: f32, size: (f32, f32), random: &mut Random) {
        self.frames += 1;
        let (dx, dy) = (self.x - mouse.0, self.y - mouse.1);
        let distance = (dx * dx + dy * dy).sqrt();
        if distance < speed || distance < 48.0 {
            self.rest(size, random);
            return;
        }
        (self.idle, self.idle_frame) = (None, 0);
        if self.idle_time > 1 {
            self.show("alert", 0);
            self.idle_time = self.idle_time.min(7) - 1;
            return;
        }
        let mut direction = String::new();
        if dy / distance > 0.5 {
            direction.push('N');
        }
        if dy / distance < -0.5 {
            direction.push('S');
        }
        if dx / distance > 0.5 {
            direction.push('W');
        }
        if dx / distance < -0.5 {
            direction.push('E');
        }
        self.show(&direction, self.frames);
        self.x = (self.x - dx / distance * speed).clamp(16.0, (size.0 - 16.0).max(16.0));
        self.y = (self.y - dy / distance * speed).clamp(16.0, (size.1 - 16.0).max(16.0));
    }
}

/// The Fatass Horse: horse.js's horse, a step at a time.
#[derive(Clone, Debug, PartialEq)]
struct Horse {
    x: f32,
    y: f32,
    /// Where it heads: the mouse, or a spot it roams to.
    target: (f32, f32),
    animation: u32,
    /// When it next roams, and whether it is roaming.
    roam_at: Option<Instant>,
    roaming: bool,
    /// The cell shown, and its opacity.
    cell: (f32, f32),
    opacity: f32,
}

/// The horse's rows in its sheet, by direction.
fn horse_row(direction: &str) -> f32 {
    match direction {
        "right" => 0.0,
        "downright" => 1.0,
        "left" => 4.0,
        "downleft" => 3.0,
        "upleft" => 5.0,
        "up" => 6.0,
        "upright" => 7.0,
        _ => 2.0,
    }
}

impl Horse {
    fn at((x, y): (f32, f32)) -> Self {
        Self { x, y, target: (x, y), animation: 0, roam_at: None, roaming: false, cell: (0.0, 2.0), opacity: 1.0 }
    }

    /// The mouse moved to `mouse`: the horse follows it, and roams again
    /// after 9 seconds of it still.
    fn follow(&mut self, mouse: (f32, f32), now: Instant) {
        self.target = mouse;
        self.roam_at = Some(now + Duration::from_secs(9));
        self.roaming = false;
    }

    /// Stands where it is until the mouse moves.
    fn stand(&mut self) {
        self.animation = 0;
        self.cell.0 = 0.0;
        if self.roaming {
            (self.roaming, self.opacity) = (false, 1.0);
        }
    }

    fn step(&mut self, options: &Motion, window: (f32, f32), now: Instant, random: &mut Random) {
        let size = options.size;
        if options.roam && self.roam_at.is_some_and(|at| at < now) {
            let angle = random.unit() as f32 * std::f32::consts::TAU;
            let distance = window.0.min(window.1) / size * 50.0;
            self.target.0 = ((self.target.0 + angle.sin() * distance) % window.0).abs();
            self.target.1 = ((self.target.1 + angle.cos() * distance) % window.1).abs();
            self.roaming = true;
            self.roam_at = None;
        }
        let (dx, dy) = (self.target.0 - self.x, self.target.1 - self.y);
        let distance = (dx * dx + dy * dy).sqrt().max(f32::EPSILON);
        let mut direction = String::new();
        if dy / distance < -0.5 {
            direction.push_str("up");
        }
        if dy / distance > 0.5 {
            direction.push_str("down");
        }
        if dx / distance < -0.5 {
            direction.push_str("left");
        }
        if dx / distance > 0.5 {
            direction.push_str("right");
        }
        let speed = if self.roaming { options.speed.min(12.0) } else { options.speed };
        if distance >= speed.max(size * 0.7) {
            self.animation += 1;
            if self.roaming {
                self.roam_at = Some(now + Duration::from_secs(3));
            }
            let diagonal = (window.0 * window.0 + window.1 * window.1).sqrt();
            if distance / diagonal > 0.5 || self.animation % 2 == 1 {
                self.x += dx / distance * speed;
                self.y += dy / distance * speed;
            }
            let inset = size / 2.0;
            self.x = self.x.clamp(inset, (window.0 - inset).max(inset));
            self.y = self.y.clamp(inset, (window.1 - inset).max(inset));
            self.cell = ((self.animation % 9) as f32, horse_row(&direction));
        } else {
            self.animation = 0;
            self.cell = (0.0, horse_row(&direction));
        }
        let near = size * 0.6;
        self.opacity = if self.roaming {
            0.8
        } else if options.fade && distance <= near {
            0.15 + distance / near * 0.85
        } else {
            1.0
        };
    }
}

/// How the pet moves, and how large the horse is: what the options may
/// change while it runs.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Motion {
    size: f32,
    speed: f32,
    fade: bool,
    roam: bool,
}

impl Motion {
    fn read(options: &Options) -> Self {
        Self {
            size: options.number("size") as f32,
            speed: options.number("speed") as f32,
            fade: options.on("fade"),
            roam: options.on("roam"),
        }
    }
}

/// Which sheet of sprites the options ask for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Look {
    Horse,
    Oneko { fur: [u8; 3], outline: [u8; 3] },
}

impl Look {
    fn read(options: &Options) -> Self {
        if options.text("horse") == HORSE_NAME {
            return Self::Horse;
        }
        let colour = |id, or| rgb(&options.text(id)).unwrap_or(or);
        Self::Oneko { fur: colour("fur", [255; 3]), outline: colour("outline", [0; 3]) }
    }

    /// Where the sheet is from, and the file it is kept in.
    fn source(self) -> (&'static str, &'static str) {
        match self {
            Self::Horse => (HORSE, "horse.png"),
            Self::Oneko { .. } => (ONEKO, "oneko.gif"),
        }
    }
}

enum Buddy {
    Cat(Cat),
    Horse(Horse),
}

struct Pet {
    buddy: Buddy,
    look: Look,
    /// The sheet the host has, and its size.
    sheet: (u32, f32, f32),
}

/// What is drawn: the middle, the size and the opacity of the pet, and the
/// part of its sheet.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Frame {
    middle: (f32, f32),
    side: f32,
    part: [f32; 4],
    opacity: f32,
}

impl Pet {
    fn at(look: Look, sheet: (u32, f32, f32), place: (f32, f32)) -> Self {
        let buddy = if look == Look::Horse { Buddy::Horse(Horse::at(place)) } else { Buddy::Cat(Cat::at(place)) };
        Self { buddy, look, sheet }
    }

    fn place(&self) -> (f32, f32) {
        match &self.buddy {
            Buddy::Cat(cat) => (cat.x, cat.y),
            Buddy::Horse(horse) => (horse.x, horse.y),
        }
    }

    fn sleep(&mut self) {
        match &mut self.buddy {
            Buddy::Cat(cat) => cat.sleep(),
            Buddy::Horse(horse) => horse.stand(),
        }
    }

    fn frame(&self, motion: &Motion) -> Frame {
        let (side, part, opacity) = match &self.buddy {
            Buddy::Cat(cat) => (CAT, [cat.sprite.0, cat.sprite.1, CAT, CAT], 1.0),
            Buddy::Horse(horse) => {
                let (width, height) = (self.sheet.1 / HORSE_COLUMNS, self.sheet.2 / HORSE_ROWS);
                (motion.size, [horse.cell.0 * width, horse.cell.1 * height, width, height], horse.opacity)
            }
        };
        Frame { middle: self.place(), side, part, opacity }
    }
}

/// Whether a pet sleeps, the mouse being still for `still`.
fn sleeps(still: Duration, front: bool) -> bool {
    still >= if front { SLEEPS_IN_FRONT } else { SLEEPS_BEHIND }
}

struct State {
    pet: Option<Pet>,
    motion: Motion,
    timer: Option<TaskHandle>,
    /// The timer is the slow one of a pet that sleeps.
    asleep: bool,
    /// What tries again to fetch the sprites.
    retry: Option<TaskHandle>,
    /// Where the mouse last was over the window, and when it moved there.
    mouse: Option<(f32, f32)>,
    moved: Instant,
    random: Random,
    /// What was last shown, so a still pet is not drawn again.
    shown: Option<Frame>,
    /// Bumped on each change of look, so an older fetch is dropped.
    load: u64,
}

struct Shared {
    host: Host,
    options: Options,
    state: Mutex<State>,
}

impl Shared {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Makes the pet what the options say. The one there is stays, and
    /// where it is, until another's sprites are here.
    fn apply(self: &Arc<Self>) {
        let look = Look::read(&self.options);
        let load = {
            let mut state = self.state();
            state.motion = Motion::read(&self.options);
            // One that sleeps shows what changed too.
            state.moved = Instant::now();
            state.load += 1;
            state.retry = None;
            if state.pet.as_ref().is_some_and(|pet| pet.look == look) {
                return;
            }
            state.load
        };
        let shared = Arc::clone(self);
        if let Ok(task) = self.host.tasks().and_then(|tasks| tasks.spawn(move || shared.load(load, look))) {
            task.detach();
        }
    }

    /// Gives the host the sheet in `bytes`; `None` when they are none.
    fn sheet(&self, bytes: &[u8], look: Look) -> Option<(u32, f32, f32)> {
        let overlay = self.host.overlay().ok()?;
        match look {
            Look::Horse => overlay.add_image(bytes).ok().map(|id| (id, HORSE_SHEET.0, HORSE_SHEET.1)),
            Look::Oneko { fur, outline } => {
                let mut cat = gif::decode(bytes, 1)?;
                let frame = cat.frames.first_mut()?;
                recolour(&mut frame.rgba, fur, outline);
                overlay.add_rgba(&frame.rgba, cat.width, cat.height).ok().map(|id| (id, cat.width as f32, cat.height as f32))
            }
        }
    }

    /// The sheet for `look`, from the plugin's folder or else fetched and
    /// put there.
    fn find(&self, look: Look) -> Result<(u32, f32, f32), String> {
        let (url, file) = look.source();
        let file = self.host.data_dir().ok().map(|folder| folder.join(file));
        if let Some(sheet) = file.as_ref().and_then(|file| std::fs::read(file).ok()).and_then(|bytes| self.sheet(&bytes, look)) {
            return Ok(sheet);
        }
        let request = Request { max_response: 4 << 20, timeout: Duration::from_secs(30), ..Request::get(url) };
        let bytes = match self.host.net().and_then(|net| net.request(&request)) {
            Ok((200, bytes)) => bytes,
            Ok((status, _)) => return Err(format!("HTTP {status}")),
            Err(status) => return Err(format!("status {status}")),
        };
        let sheet = self.sheet(&bytes, look).ok_or("they are not a picture")?;
        // Kept only now that it is known to be one. Without it they are
        // fetched again next time.
        if let Some(file) = file {
            let _ = std::fs::write(file, &bytes);
        }
        Ok(sheet)
    }

    /// Puts the pet that looks like `look` in the place of the one there is.
    fn load(self: &Arc<Self>, load: u64, look: Look) {
        let found = self.find(look);
        let Ok(overlay) = self.host.overlay() else { return };
        let mut state = self.state();
        if state.load != load {
            if let Ok((image, ..)) = found {
                let _ = overlay.remove_image(image);
            }
            return;
        }
        let sheet = match found {
            Ok(sheet) => sheet,
            Err(why) => {
                let shared = Arc::clone(self);
                state.retry = self.host.tasks().and_then(|tasks| tasks.after(RETRY, move || shared.load(load, look))).ok();
                drop(state);
                self.host.log(LogLevel::WARN, &format!("the sprites could not be fetched: {why}"));
                self.options.set_notice("The pet's pictures could not be fetched. It tries again every minute.");
                return;
            }
        };
        let old = state.pet.take();
        let place = old.as_ref().map_or(START, Pet::place);
        state.pet = Some(Pet::at(look, sheet, place));
        state.shown = None;
        self.run(&mut state, false);
        drop(state);
        if let Some(old) = old {
            let _ = overlay.remove_image(old.sheet.0);
        }
        self.options.set_notice("");
        self.host.log(LogLevel::INFO, &format!("{} follows the mouse", if look == Look::Horse { "the horse" } else { "Oneko" }));
    }

    /// Starts the timer: the slow one for a pet that sleeps.
    fn run(self: &Arc<Self>, state: &mut State, asleep: bool) {
        let every = if asleep { LOOK } else { STEP };
        let shared = Arc::clone(self);
        state.asleep = asleep;
        state.timer = self.host.tasks().and_then(|tasks| tasks.every(every, every, move || shared.tick())).ok();
    }

    fn tick(self: &Arc<Self>) -> TimerAction {
        let Ok(overlay) = self.host.overlay() else { return TimerAction::Stop };
        // There is none while Phoenix is closed to the tray.
        let window = overlay.window().ok().filter(|window| window.width >= 1.0 && window.height >= 1.0);
        // Held while drawing, so a pet taken away is not drawn after it.
        let mut state = self.state();
        let state = &mut *state;
        let Some(pet) = state.pet.as_mut() else { return TimerAction::Stop };
        let now = Instant::now();
        let moved = window.as_ref().and_then(|window| window.cursor).filter(|&cursor| state.mouse != Some(cursor));
        if let Some(cursor) = moved {
            (state.mouse, state.moved) = (Some(cursor), now);
        }
        let asleep = window.as_ref().is_none_or(|window| sleeps(now.duration_since(state.moved), window.front));
        if asleep && state.asleep {
            return TimerAction::Continue;
        }
        if asleep {
            pet.sleep();
        } else if let Some(window) = &window {
            let size = (window.width, window.height);
            match &mut pet.buddy {
                Buddy::Cat(cat) => cat.step(state.mouse.unwrap_or((cat.x, cat.y)), state.motion.speed, size, &mut state.random),
                Buddy::Horse(horse) => {
                    if let Some(cursor) = moved {
                        horse.follow(cursor, now);
                    }
                    horse.step(&state.motion, size, now, &mut state.random);
                }
            }
        }
        let frame = pet.frame(&state.motion);
        if state.shown != Some(frame) {
            let first = state.shown.is_none();
            state.shown = Some(frame);
            let Frame { middle: (x, y), side, part, opacity } = frame;
            let placement = Placement::window(Spot::TopLeft, side, side).offset(x - side / 2.0, y - side / 2.0);
            let mut drawing = Drawing::new();
            drawing.image_part(pet.sheet.0, [0.0, 0.0, side, side], part).opacity(opacity);
            if overlay.show(SURFACE, &placement).is_ok() && overlay.draw(SURFACE, &drawing).is_ok() && first {
                self.host.log(LogLevel::INFO, "drew the buddy over the window");
            }
        }
        if asleep == state.asleep {
            return TimerAction::Continue;
        }
        self.run(state, asleep);
        TimerAction::Stop
    }
}

struct CursorBuddy {
    shared: Arc<Shared>,
}

impl Plugin for CursorBuddy {
    fn new(host: Host) -> Result<Self, Status> {
        let options = Options::load(host, OPTIONS)?;
        let state = Mutex::new(State {
            pet: None,
            motion: Motion::read(&options),
            timer: None,
            asleep: false,
            retry: None,
            mouse: None,
            moved: Instant::now(),
            random: Random::new(),
            shown: None,
            load: 0,
        });
        Ok(Self { shared: Arc::new(Shared { host, options, state }) })
    }

    fn start(&mut self) -> Result<(), Status> {
        let shared = &self.shared;
        // Nothing is drawn without it.
        shared.host.overlay()?;
        shared.options.publish(TITLE, DESCRIPTION)?;
        let user = (&raw const self.shared).cast_mut().cast();
        // SAFETY: the plugin instance, and the Arc in it, outlive the
        // registration; the host drains events before dropping it.
        unsafe { shared.options.settings().set_handler(Some(on_setting), user)? };
        shared.apply();
        Ok(())
    }

    fn stop(&mut self) -> Result<(), Status> {
        let mut state = self.shared.state();
        state.load += 1;
        (state.timer, state.retry) = (None, None);
        if let Some(pet) = state.pet.take()
            && let Ok(overlay) = self.shared.host.overlay()
        {
            let _ = overlay.hide(SURFACE);
            let _ = overlay.remove_image(pet.sheet.0);
        }
        Ok(())
    }
}

unsafe extern "C" fn on_setting(user: *mut c_void, id: PcStr, _channel: u64, value: u8) {
    let _ = std::panic::catch_unwind(|| {
        // SAFETY: the user pointer is the plugin's `Arc<Shared>`.
        let shared = unsafe { &*user.cast::<Arc<Shared>>() };
        let Ok(id) = (unsafe { id.as_str() }) else { return };
        if let Ok(true) = shared.options.handle(id, value) {
            shared.apply();
        }
    });
}

export_plugin! {
    type: CursorBuddy,
    id: "protonncord.cursor-buddy",
    name: "CursorBuddy",
    version: "0.1.0",
    capabilities: ["overlay", "net", "tasks", "settings", "storage"]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn colours_are_read_and_the_cat_recoloured() {
        assert_eq!(rgb("#ff8000"), Some([255, 128, 0]));
        assert_eq!(rgb("FF8000"), Some([255, 128, 0]));
        assert_eq!(rgb("#fff"), None);
        let mut pixels = vec![255, 255, 255, 255, 0, 0, 0, 255, 9, 9, 9, 255];
        recolour(&mut pixels, [1, 2, 3], [4, 5, 6]);
        assert_eq!(pixels, [1, 2, 3, 255, 4, 5, 6, 255, 9, 9, 9, 255]);
    }

    #[test]
    fn the_cat_runs_to_the_mouse_and_rests_there() {
        let mut cat = Cat::at(START);
        let mut random = Random::new();
        let window = (800.0, 600.0);
        cat.step((400.0, 32.0), 10.0, window, &mut random);
        // Running east: the first E sprite, 10 pixels on.
        assert_eq!((cat.x, cat.y), (42.0, 32.0));
        assert_eq!(cat.sprite, (3.0 * CAT, 1.0 * CAT));
        for _ in 0..60 {
            cat.step((400.0, 32.0), 10.0, window, &mut random);
        }
        assert!((cat.x - 400.0).abs() < 48.0, "caught up: {}", cat.x);
        assert!(cat.idle_time > 0);
        // Leaving again: alert first.
        cat.idle_time = 5;
        cat.step((40.0, 300.0), 10.0, window, &mut random);
        assert_eq!(cat.sprite, (7.0 * CAT, 3.0 * CAT));
    }

    #[test]
    fn the_horse_follows_then_roams() {
        let options = Motion { size: 120.0, speed: 10.0, fade: true, roam: true };
        let mut horse = Horse::at((60.0, 60.0));
        let mut random = Random::new();
        let start = Instant::now();
        horse.follow((600.0, 60.0), start);
        for _ in 0..4 {
            horse.step(&options, (800.0, 600.0), start, &mut random);
        }
        // Right; far off, it moves every step.
        assert_eq!(horse.cell.1, 0.0);
        assert_eq!(horse.x, 100.0);
        assert!(!horse.roaming);
        horse.step(&options, (800.0, 600.0), start + Duration::from_secs(10), &mut random);
        assert!(horse.roaming);
        assert_eq!(horse.opacity, 0.8);
        horse.stand();
        assert_eq!((horse.roaming, horse.opacity, horse.cell.0), (false, 1.0, 0.0));
    }

    #[test]
    fn a_pet_sleeps_when_the_mouse_is_left_alone() {
        assert!(!sleeps(Duration::from_secs(70), true) && sleeps(Duration::from_secs(70), false));
        assert!(sleeps(Duration::from_secs(301), true) && !sleeps(Duration::from_secs(5), false));
        let mut pet = Pet::at(Look::Oneko { fur: [255; 3], outline: [0; 3] }, (1, 256.0, 128.0), (90.0, 50.0));
        pet.sleep();
        let motion = Motion { size: 120.0, speed: 10.0, fade: true, roam: true };
        let frame = pet.frame(&motion);
        assert_eq!((frame.middle, frame.side, frame.part), ((90.0, 50.0), CAT, [2.0 * CAT, 0.0, CAT, CAT]));
        // The horse is as large as is asked for, wherever it was.
        let horse = Pet::at(Look::Horse, (1, HORSE_SHEET.0, HORSE_SHEET.1), pet.place()).frame(&motion);
        assert_eq!((horse.middle, horse.side, horse.part), ((90.0, 50.0), 120.0, [0.0, 320.0, 160.0, 160.0]));
    }
}
