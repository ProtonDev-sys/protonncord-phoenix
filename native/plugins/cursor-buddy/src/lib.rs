//! CursorBuddy: Equicord's plugin of the same name for Phoenix. A pet
//! follows the mouse over Phoenix's window: Oneko the cat, who naps and
//! scratches when it catches up, or the Fatass Horse, who wanders off when
//! the mouse is left alone. Each is a small surface over the window that
//! clicks go through.
//!
//! The sprites are the ones Equicord uses, fetched from their own
//! repositories at the same commits. The horse's window shake is left out:
//! a plugin does not move Phoenix's window.

use protoncord_phoenix_api::{
    Drawing, Host, LogLevel, PcStr, Placement, Plugin, Request, Spot, Status, TaskHandle, TimerAction, export_plugin,
    options::{Opt, Options},
};
use protonncord_plugin_kit::{
    gif,
    sounds::{Random, number},
};
use std::{
    ffi::c_void,
    sync::{Arc, Mutex, PoisonError},
    time::{Duration, Instant},
};

const TITLE: &str = "CursorBuddy";
const DESCRIPTION: &str = "A pet that follows your mouse over Phoenix's window.";
const OPTIONS: &[Opt] = &[
    Opt::section("Buddy", ""),
    Opt::switch("horse", "Fatass Horse", "In place of Oneko the cat", false),
    Opt::text("speed", "Speed", "Pixels a step", "10"),
    Opt::text("fps", "Frame rate", "Steps a second, up to 60", "24"),
    Opt::section("Oneko", ""),
    Opt::text("fur", "Fur colour", "As #rrggbb", "#FFFFFF"),
    Opt::text("outline", "Outline colour", "As #rrggbb", "#000000"),
    Opt::section("Fatass Horse", ""),
    Opt::text("size", "Size", "In pixels", "120"),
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
    for pixel in rgba.chunks_exact_mut(4) {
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
    fn new() -> Self {
        Self { x: 32.0, y: 32.0, frames: 0, idle_time: 0, idle: None, idle_frame: 0, sprite: (3.0 * CAT, 3.0 * CAT) }
    }

    fn show(&mut self, name: &str, frame: u32) {
        let sprites = cat_sprites(name);
        let (x, y) = sprites[frame as usize % sprites.len()];
        self.sprite = (-x as f32 * CAT, -y as f32 * CAT);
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
    fn new(size: f32) -> Self {
        let middle = size / 2.0;
        Self { x: middle, y: middle, target: (middle, middle), animation: 0, roam_at: None, roaming: false, cell: (0.0, 2.0), opacity: 1.0 }
    }

    /// The mouse moved to `mouse`: the horse follows it, and roams again
    /// after 9 seconds of it still.
    fn follow(&mut self, mouse: (f32, f32), now: Instant) {
        self.target = mouse;
        self.roam_at = Some(now + Duration::from_secs(9));
        self.roaming = false;
    }

    fn step(&mut self, options: &HorseOptions, window: (f32, f32), now: Instant, random: &mut Random) {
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

#[derive(Clone, Copy, Debug, PartialEq)]
struct HorseOptions {
    size: f32,
    speed: f32,
    fade: bool,
    roam: bool,
}

enum Buddy {
    Cat(Cat),
    Horse(Horse, HorseOptions),
}

struct State {
    buddy: Option<Buddy>,
    /// The sheet the host has, and its size.
    sheet: Option<(u32, f32, f32)>,
    timer: Option<TaskHandle>,
    /// Where the mouse last was over the window.
    mouse: Option<(f32, f32)>,
    random: Random,
    /// What was last shown, so a still buddy is not drawn again.
    shown: Option<(f32, f32, (f32, f32), f32)>,
    /// Bumped on each load, so an older fetch is dropped.
    load: u64,
}

struct Shared {
    host: Host,
    options: Options,
    state: Mutex<State>,
}

impl Shared {
    /// Stops the buddy and starts it again as the options say.
    fn load(self: &Arc<Self>) {
        let load = {
            let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
            self.unload(&mut state);
            state.load += 1;
            state.load
        };
        let shared = Arc::clone(self);
        if let Ok(tasks) = self.host.tasks() {
            let _ = tasks.spawn(move || shared.fetch(load)).map(TaskHandle::detach);
        }
    }

    fn unload(&self, state: &mut State) {
        if let Some(timer) = state.timer.take() {
            let _ = timer.cancel();
        }
        if let Some((image, _, _)) = state.sheet.take()
            && let Ok(overlay) = self.host.overlay()
        {
            let _ = overlay.hide(SURFACE);
            let _ = overlay.remove_image(image);
        }
        (state.buddy, state.shown) = (None, None);
    }

    fn fetch(self: &Arc<Self>, load: u64) {
        let horse = self.options.on("horse");
        let request = Request { max_response: 4 << 20, timeout: Duration::from_secs(30), ..Request::get(if horse { HORSE } else { ONEKO }) };
        let bytes = match self.host.net().and_then(|net| net.request(&request)) {
            Ok((200, bytes)) => bytes,
            Ok((status, _)) => {
                self.host.log(LogLevel::WARN, &format!("the sprites could not be fetched: HTTP {status}"));
                return;
            }
            Err(status) => {
                self.host.log(LogLevel::WARN, &format!("the sprites could not be fetched: status {status}"));
                return;
            }
        };
        let Ok(overlay) = self.host.overlay() else { return };
        let sheet = if horse {
            overlay.add_image(&bytes).ok().map(|id| (id, 1440.0, 1280.0))
        } else {
            gif::decode(&bytes, 1).and_then(|mut cat| {
                let mut frame = cat.frames.remove(0);
                let fur = rgb(&self.options.text("fur")).unwrap_or([255, 255, 255]);
                let outline = rgb(&self.options.text("outline")).unwrap_or([0, 0, 0]);
                recolour(&mut frame.rgba, fur, outline);
                overlay.add_rgba(&frame.rgba, cat.width, cat.height).ok().map(|id| (id, cat.width as f32, cat.height as f32))
            })
        };
        let Some(sheet) = sheet else {
            self.host.log(LogLevel::WARN, "the host did not take the sprites");
            return;
        };
        let fps = number(&self.options.text("fps"), 24.0, 1.0, 60.0);
        let speed = number(&self.options.text("speed"), 10.0, 0.0, 200.0) as f32;
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        if state.load != load {
            let _ = overlay.remove_image(sheet.0);
            return;
        }
        state.buddy = Some(if horse {
            let options = HorseOptions {
                size: number(&self.options.text("size"), 120.0, 16.0, 480.0) as f32,
                speed,
                fade: self.options.on("fade"),
                roam: self.options.on("roam"),
            };
            Buddy::Horse(Horse::new(options.size), options)
        } else {
            Buddy::Cat(Cat::new())
        });
        state.sheet = Some(sheet);
        let every = Duration::from_secs_f64(1.0 / fps);
        let shared = Arc::clone(self);
        state.timer = self.host.tasks().and_then(|tasks| tasks.every(every, every, move || shared.tick(speed))).ok();
        drop(state);
        self.host.log(LogLevel::INFO, &format!("{} follows the mouse", if horse { "the horse" } else { "Oneko" }));
    }

    fn tick(&self, speed: f32) -> TimerAction {
        let Ok(overlay) = self.host.overlay() else { return TimerAction::Stop };
        let Ok(window) = overlay.window() else { return TimerAction::Continue };
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let state = &mut *state;
        let Some((image, sheet_width, sheet_height)) = state.sheet else { return TimerAction::Stop };
        let now = Instant::now();
        let moved = window.cursor.filter(|&cursor| state.mouse != Some(cursor));
        if let Some(cursor) = window.cursor {
            state.mouse = Some(cursor);
        }
        let size = (window.width, window.height);
        let (x, y, side, source, opacity) = match state.buddy.as_mut() {
            Some(Buddy::Cat(cat)) => {
                let mouse = state.mouse.unwrap_or((cat.x, cat.y));
                cat.step(mouse, speed, size, &mut state.random);
                (cat.x, cat.y, CAT, [cat.sprite.0, cat.sprite.1, CAT, CAT], 1.0)
            }
            Some(Buddy::Horse(horse, options)) => {
                if let Some(cursor) = moved {
                    horse.follow(cursor, now);
                }
                horse.step(options, size, now, &mut state.random);
                let (cell_width, cell_height) = (sheet_width / HORSE_COLUMNS, sheet_height / HORSE_ROWS);
                let source = [horse.cell.0 * cell_width, horse.cell.1 * cell_height, cell_width, cell_height];
                (horse.x, horse.y, options.size, source, horse.opacity)
            }
            None => return TimerAction::Stop,
        };
        let shown = (x, y, (source[0], source[1]), opacity);
        if state.shown == Some(shown) {
            return TimerAction::Continue;
        }
        let first = state.shown.is_none();
        state.shown = Some(shown);
        let placement = Placement::window(Spot::TopLeft, side, side).offset(x - side / 2.0, y - side / 2.0);
        let mut drawing = Drawing::new();
        drawing.image_part(image, [0.0, 0.0, side, side], source).opacity(opacity);
        if overlay.show(SURFACE, &placement).is_ok() && overlay.draw(SURFACE, &drawing).is_ok() && first {
            self.host.log(LogLevel::INFO, "drew the buddy over the window");
        }
        TimerAction::Continue
    }
}

struct CursorBuddy {
    shared: Arc<Shared>,
}

impl Plugin for CursorBuddy {
    fn new(host: Host) -> Result<Self, Status> {
        let options = Options::load(host, OPTIONS)?;
        let state = Mutex::new(State {
            buddy: None,
            sheet: None,
            timer: None,
            mouse: None,
            random: Random::new(),
            shown: None,
            load: 0,
        });
        Ok(Self { shared: Arc::new(Shared { host, options, state }) })
    }

    fn start(&mut self) -> Result<(), Status> {
        let shared = &self.shared;
        shared.options.publish(TITLE, DESCRIPTION)?;
        let user = (&raw const self.shared).cast_mut().cast();
        // SAFETY: the plugin instance, and the Arc in it, outlive the
        // registration; the host drains events before dropping it.
        unsafe { shared.options.settings().set_handler(Some(on_setting), user)? };
        shared.load();
        Ok(())
    }

    fn stop(&mut self) -> Result<(), Status> {
        let mut state = self.shared.state.lock().unwrap_or_else(PoisonError::into_inner);
        self.shared.unload(&mut state);
        state.load += 1;
        Ok(())
    }
}

unsafe extern "C" fn on_setting(user: *mut c_void, id: PcStr, _channel: u64, value: u8) {
    let _ = std::panic::catch_unwind(|| {
        // SAFETY: the user pointer is the plugin's `Arc<Shared>`.
        let shared = unsafe { &*user.cast::<Arc<Shared>>() };
        let Ok(id) = (unsafe { id.as_str() }) else { return };
        if let Ok(true) = shared.options.handle(id, value) {
            shared.load();
        }
    });
}

export_plugin! {
    type: CursorBuddy,
    id: "protonncord.cursor-buddy",
    name: "CursorBuddy",
    version: "0.1.0",
    capabilities: ["overlay", "net", "tasks", "settings", "storage", "desktop"]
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
        let mut cat = Cat::new();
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
        let options = HorseOptions { size: 120.0, speed: 10.0, fade: true, roam: true };
        let mut horse = Horse::new(120.0);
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
    }
}
