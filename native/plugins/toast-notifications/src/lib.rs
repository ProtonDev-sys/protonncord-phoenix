//! ToastNotifications: Equicord's plugin of the same name for Phoenix.
//! Shows a small card in a corner of Phoenix's window for a mention of
//! you, a direct message or, if you want, a friend's message in a server:
//! who sent it, where, and what it says. People you blocked, messages sent
//! silently and the conversation you are looking at show none. A click
//! opens the message; the card closes by itself after a few seconds, and
//! waits while the mouse is over it.

use protoncord_phoenix_api::{
    Align, Drawing, EVENT_MESSAGE_CREATE, Event, Host, LogLevel, OVERLAY_EVENT_CLICK, OVERLAY_EVENT_LEAVE,
    OVERLAY_EVENT_MOVE, OverlayEvent, PcStr, Placement, Plugin, Request, Spot, Status, TaskHandle, Text, TimerAction,
    event_bit, export_plugin,
    options::{Opt, Options, Row},
};
use protonncord_plugin_kit::{
    cdn,
    pings::{self, Rules},
    user_name,
};
use std::{
    ffi::c_void,
    sync::{
        Arc, Mutex, PoisonError,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

const OPTIONS: &[Opt] = &[
    Opt::switch("mentions", "Mentions of you", "", true),
    Opt::switch("dms", "Direct messages", "", true),
    Opt::switch("friends", "Friends in servers", "", false),
    Opt::choice("corner", "Corner", "", &CORNERS, CORNERS[0]),
    Opt::slider("seconds", "Time shown", (1.0, 30.0, 1.0), "s", "5"),
];
const CORNERS: [&str; 4] = ["Bottom right", "Bottom left", "Top right", "Top left"];

/// A card's size, in Phoenix's logical pixels, and the gap around cards.
const WIDTH: f32 = 360.0;
const HEIGHT: f32 = 98.0;
const GAP: f32 = 12.0;
/// The most cards at once; a new one past that closes the oldest.
const MOST: usize = 3;
/// The longest body kept.
const LONGEST: usize = 300;
/// How often the cards' timers are drawn.
const TICK: Duration = Duration::from_millis(100);
/// The most avatars kept for cards to come.
const AVATARS: usize = 24;

/// How long a card stays, from the option: 1 to 30 seconds, else 5.
fn seconds(text: &str) -> Duration {
    let seconds = text.trim().parse::<f32>().ok().filter(|seconds| seconds.is_finite()).unwrap_or(5.0);
    Duration::from_secs_f32(seconds.clamp(1.0, 30.0))
}

/// One card.
struct Card {
    surface: String,
    title: String,
    place: String,
    body: String,
    /// The avatar's link, and its image once the host has it.
    avatar: String,
    image: Option<u32>,
    /// Where a click goes: the channel and message, or nowhere.
    channel: u64,
    message: u64,
    /// How long it has been shown, not counting while the mouse was on it.
    shown: Duration,
    since: Option<Instant>,
}

impl Card {
    fn elapsed(&self) -> Duration {
        self.shown + self.since.map_or(Duration::ZERO, |since| since.elapsed())
    }
}

/// Where the cards stand: the corner, and how far each is from it.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Corner {
    top: bool,
    left: bool,
}

impl Corner {
    /// The corner of a name in [`CORNERS`].
    fn named(name: &str) -> Self {
        Self { top: name.starts_with("Top"), left: name.ends_with("left") }
    }

    fn name(self) -> &'static str {
        CORNERS[usize::from(self.top) * 2 + usize::from(self.left)]
    }

    /// Before the corner was one choice it was two switches: takes over
    /// what they were set to, once.
    fn take_over(host: Host) -> Result<(), Status> {
        const NAMESPACE: &str = "options";
        let storage = host.storage()?;
        let read = storage.begin_read(NAMESPACE)?;
        let (chosen, top, left) = (read.get("corner")?, read.get("top")?, read.get("left")?);
        read.abort()?;
        if top.is_none() && left.is_none() {
            return Ok(());
        }
        let on = |switch: Option<Vec<u8>>| switch.as_deref() == Some(&[1]);
        let mut write = storage.begin_write(NAMESPACE)?;
        if chosen.is_none() {
            write.put("corner", Self { top: on(top), left: on(left) }.name())?;
        }
        write.delete("top")?;
        write.delete("left")?;
        write.commit()
    }

    /// The `index`th card from the corner (0 the newest).
    fn placement(self, index: usize) -> Placement {
        let at = match (self.top, self.left) {
            (false, false) => Spot::BottomRight,
            (false, true) => Spot::BottomLeft,
            (true, false) => Spot::TopRight,
            (true, true) => Spot::TopLeft,
        };
        let step = index as f32 * (HEIGHT + GAP / 2.0);
        // Under Phoenix's title bar at the top.
        let y = if self.top { 40.0 + step } else { -GAP - step };
        let x = if self.left { GAP } else { -GAP };
        Placement::window(at, WIDTH, HEIGHT).offset(x, y).input(protoncord_phoenix_api::Input::Clicks)
    }
}

/// What a card shows, `left` of its time still to go (0 to 1).
fn drawing(card: &Card, left: f32) -> Drawing {
    let mut drawing = Drawing::new();
    drawing.rect(0.0, 0.0, WIDTH, HEIGHT, 8.0, "#232428");
    drawing.outline([0.5, 0.5, WIDTH - 1.0, HEIGHT - 1.0], 8.0, "#ffffff1a", 1.0);
    match card.image {
        Some(image) => {
            drawing.image(image, 14.0, 16.0, 40.0, 40.0).radius(20.0);
        }
        None => {
            drawing.ellipse(34.0, 36.0, 20.0, 20.0, "#5865f2");
            let initial: String = card.title.chars().next().map(|c| c.to_uppercase().collect()).unwrap_or_default();
            drawing.text(
                Text::new(&initial, 14.0, 16.0, 40.0, 40.0)
                    .color("#ffffff")
                    .size(18.0)
                    .weight(600)
                    .align(Align::Center)
                    .valign(Align::Center),
            );
        }
    }
    let text_left = 68.0;
    let text_width = WIDTH - text_left - 40.0;
    drawing.text(Text::new(&card.title, text_left, 12.0, text_width, 20.0).color("#f2f3f5").size(15.0).weight(600));
    drawing.text(Text::new(&card.place, text_left, 32.0, text_width, 16.0).color("#b5bac1").size(12.0));
    drawing.text(Text::new(&card.body, text_left, 50.0, WIDTH - text_left - 14.0, 40.0).size(14.0).wrap());
    // The close cross.
    drawing.text(
        Text::new("\u{2715}", WIDTH - 34.0, 8.0, 24.0, 24.0)
            .color("#b5bac1")
            .size(13.0)
            .align(Align::Center)
            .valign(Align::Center),
    );
    // The time still to go, along the foot.
    let bar = (WIDTH - 16.0) * left.clamp(0.0, 1.0);
    if bar > 0.5 {
        drawing.rect(8.0, HEIGHT - 4.0, bar, 2.0, 1.0, "#5865f2");
    }
    drawing
}

/// Whether a click at `(x, y)` on a card is on its close cross.
fn on_close(x: f32, y: f32) -> bool {
    x >= WIDTH - 40.0 && y <= 36.0
}

struct State {
    cards: Vec<Card>,
    next: u64,
    /// Avatars the host has, by link, oldest first.
    avatars: Vec<(String, u32)>,
    timer: Option<TaskHandle>,
}

struct Shared {
    host: Host,
    options: Options,
    state: Mutex<State>,
    /// Whether the log says that an own message met the rules.
    said: AtomicBool,
}

impl Shared {
    fn event(self: &Arc<Self>, event: &Event<'_>) {
        let Ok(events) = self.host.events() else { return };
        let on = |id: &str| self.options.on(id);
        let rules = Rules { mentions: on("mentions"), dms: on("dms"), friends: on("friends") };
        let Some(message) = rules.message(events, event) else { return };
        if event.user == event.account {
            // The account's own messages never show a card; saying so once
            // shows the rules ran.
            if !self.said.swap(true, Ordering::AcqRel) {
                self.host.log(LogLevel::INFO, "your own message never shows a card");
            }
            return;
        }
        if self.open_in_front(event.channel) {
            return;
        }
        let place = Some(pings::place(events, event)).filter(|place| !place.is_empty());
        let place = place.unwrap_or_else(|| "Direct message".to_owned());
        let author = &message["author"];
        let name = user_name(author).unwrap_or("Someone").to_owned();
        let avatar = cdn::avatar(
            event.user,
            cdn::hash(&author["avatar"]),
            author["discriminator"].as_str(),
            64,
            true,
        );
        self.show(name, place, pings::said(&message, LONGEST), avatar, event.channel, event.message);
    }

    /// Whether `channel` is open in Phoenix and Phoenix is in front.
    fn open_in_front(&self, channel: u64) -> bool {
        let open = self.host.navigation().and_then(|navigation| navigation.current()).ok().flatten();
        open == Some(channel) && self.host.overlay().and_then(|overlay| overlay.window()).is_ok_and(|window| window.front)
    }

    /// Shows a card, newest nearest the corner.
    fn show(self: &Arc<Self>, title: String, place: String, body: String, avatar: String, channel: u64, message: u64) {
        let Ok(overlay) = self.host.overlay() else { return };
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        state.next += 1;
        let image = state.avatars.iter().find(|(link, _)| *link == avatar).map(|(_, id)| *id);
        let card = Card {
            surface: format!("toast-{}", state.next),
            title,
            place,
            body,
            avatar: avatar.clone(),
            image,
            channel,
            message,
            shown: Duration::ZERO,
            since: Some(Instant::now()),
        };
        state.cards.insert(0, card);
        while state.cards.len() > MOST {
            if let Some(oldest) = state.cards.pop() {
                let _ = overlay.hide(&oldest.surface);
            }
        }
        self.lay_out(&state);
        let surface = state.cards[0].surface.clone();
        if state.timer.is_none() {
            let shared = Arc::clone(self);
            state.timer = self.host.tasks().and_then(|tasks| tasks.every(TICK, TICK, move || shared.tick())).ok();
        }
        drop(state);
        self.host.log(LogLevel::INFO, &format!("showed a card in {}", surface));
        if image.is_none() {
            let shared = Arc::clone(self);
            if let Ok(tasks) = self.host.tasks() {
                let _ = tasks.spawn(move || shared.fetch(&avatar)).map(TaskHandle::detach);
            }
        }
    }

    /// Places and draws every card.
    fn lay_out(&self, state: &State) {
        let Ok(overlay) = self.host.overlay() else { return };
        let corner = Corner::named(&self.options.text("corner"));
        let length = seconds(&self.options.text("seconds"));
        for (index, card) in state.cards.iter().enumerate() {
            if overlay.show(&card.surface, &corner.placement(index)).is_err() {
                continue;
            }
            let left = 1.0 - card.elapsed().as_secs_f32() / length.as_secs_f32();
            let _ = overlay.draw(&card.surface, &drawing(card, left));
        }
    }

    /// Downloads an avatar and draws it on the cards that show it.
    fn fetch(&self, link: &str) {
        let answer = self.host.net().and_then(|net| net.request(&Request::get(link)));
        let bytes = match answer {
            Ok((200, bytes)) => bytes,
            Ok((status, _)) => {
                self.host.log(LogLevel::WARN, &format!("an avatar could not be downloaded: HTTP {status}"));
                return;
            }
            Err(status) => {
                self.host.log(LogLevel::WARN, &format!("an avatar could not be downloaded: status {status}"));
                return;
            }
        };
        let Ok(overlay) = self.host.overlay() else { return };
        let id = match overlay.add_image(&bytes) {
            Ok(id) => id,
            Err(status) => {
                self.host.log(LogLevel::WARN, &format!("the host did not take an avatar: status {status}"));
                return;
            }
        };
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        state.avatars.push((link.to_owned(), id));
        if state.avatars.len() > AVATARS {
            let (_, old) = state.avatars.remove(0);
            let _ = overlay.remove_image(old);
            for card in &mut state.cards {
                if card.image == Some(old) {
                    card.image = None;
                }
            }
        }
        for card in &mut state.cards {
            if card.avatar == link {
                card.image = Some(id);
            }
        }
        self.lay_out(&state);
        self.host.log(LogLevel::INFO, "drew an avatar on a card");
    }

    /// Redraws the cards' timers and closes the cards whose time is up.
    fn tick(&self) -> TimerAction {
        let Ok(overlay) = self.host.overlay() else { return TimerAction::Stop };
        let length = seconds(&self.options.text("seconds"));
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let before = state.cards.len();
        state.cards.retain(|card| {
            let done = card.elapsed() >= length;
            if done {
                let _ = overlay.hide(&card.surface);
            }
            !done
        });
        if state.cards.len() != before {
            self.host.log(LogLevel::INFO, "a card closed as its time was up");
        }
        if state.cards.is_empty() {
            // Stopping ends it; cancelling from inside it is not needed.
            if let Some(timer) = state.timer.take() {
                timer.detach();
            }
            return TimerAction::Stop;
        }
        if state.cards.len() != before {
            self.lay_out(&state);
        } else {
            for card in state.cards.iter().filter(|card| card.since.is_some()) {
                let left = 1.0 - card.elapsed().as_secs_f32() / length.as_secs_f32();
                let _ = overlay.draw(&card.surface, &drawing(card, left));
            }
        }
        TimerAction::Continue
    }

    /// A click, a move or the mouse leaving one of the cards.
    fn on_card(&self, event: &OverlayEvent<'_>) {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let Some(at) = state.cards.iter().position(|card| card.surface == event.surface) else { return };
        match event.kind {
            OVERLAY_EVENT_MOVE => {
                // The time stops while the mouse is on a card.
                let card = &mut state.cards[at];
                if let Some(since) = card.since.take() {
                    card.shown += since.elapsed();
                }
            }
            OVERLAY_EVENT_LEAVE => {
                let card = &mut state.cards[at];
                card.since.get_or_insert_with(Instant::now);
            }
            OVERLAY_EVENT_CLICK => {
                let (x, y) = event.point().unwrap_or_default();
                let card = state.cards.remove(at);
                if let Ok(overlay) = self.host.overlay() {
                    let _ = overlay.hide(&card.surface);
                }
                // Phoenix's window cannot be switched to another
                // conversation yet (see chat.jump): only a message in the
                // one open is moved to.
                let open = self.host.navigation().and_then(|navigation| navigation.current()).ok().flatten();
                if on_close(x, y) || card.channel == 0 || open != Some(card.channel) {
                    self.host.log(LogLevel::INFO, "a card was closed");
                } else {
                    let jumped = self.host.chat().and_then(|chat| chat.jump(card.channel, card.message));
                    match jumped {
                        Ok(()) => self.host.log(LogLevel::INFO, "a card opened its message"),
                        Err(status) => self.host.log(LogLevel::WARN, &format!("a card could not open its message: status {status}")),
                    }
                }
                self.lay_out(&state);
            }
            _ => {}
        }
    }

    /// The page's button: a card as a message would show it.
    fn example(self: &Arc<Self>) {
        let avatar = cdn::avatar(0, None, Some("0"), 64, true);
        self.show(
            "ToastNotifications".to_owned(),
            "An example".to_owned(),
            "This is how a message is shown. Click the card to close it.".to_owned(),
            avatar,
            0,
            0,
        );
    }
}

struct ToastNotifications {
    shared: Arc<Shared>,
}

impl Plugin for ToastNotifications {
    fn new(host: Host) -> Result<Self, Status> {
        Corner::take_over(host)?;
        let state = Mutex::new(State { cards: Vec::new(), next: 0, avatars: Vec::new(), timer: None });
        Ok(Self { shared: Arc::new(Shared { host, options: Options::load(host, OPTIONS)?, state, said: AtomicBool::new(false) }) })
    }

    fn start(&mut self) -> Result<(), Status> {
        let shared = &self.shared;
        shared.options.publish("ToastNotifications", "Shows messages for you in a corner of Phoenix's window.")?;
        shared.options.set_extra(vec![Row::Button {
            id: "example".into(),
            title: "Try it".into(),
            subtitle: String::new(),
            label: "Show".into(),
        }])?;
        let user = (&raw const self.shared).cast_mut().cast();
        // SAFETY: the plugin instance, and the Arc in it, outlive the
        // registration; the host drains events before dropping it.
        unsafe { shared.options.settings().set_handler(Some(on_setting), user)? };
        let cards = Arc::clone(shared);
        shared.host.overlay()?.set_handler(move |event| cards.on_card(event))?;
        let events = Arc::clone(shared);
        shared.host.events()?.subscribe(event_bit(EVENT_MESSAGE_CREATE), move |event| events.event(event))
    }

    fn stop(&mut self) -> Result<(), Status> {
        if let Ok(events) = self.shared.host.events() {
            let _ = events.unsubscribe();
        }
        let mut state = self.shared.state.lock().unwrap_or_else(PoisonError::into_inner);
        state.timer = None;
        if let Ok(overlay) = self.shared.host.overlay() {
            for card in state.cards.drain(..) {
                let _ = overlay.hide(&card.surface);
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
        if id == "example" {
            shared.example();
            return;
        }
        if let Ok(true) = shared.options.handle(id, value) {
            let state = shared.state.lock().unwrap_or_else(PoisonError::into_inner);
            shared.lay_out(&state);
        }
    });
}

export_plugin! {
    type: ToastNotifications,
    id: "protonncord.toast-notifications",
    name: "ToastNotifications",
    version: "0.1.0",
    capabilities: ["events", "overlay", "chat", "navigation", "net", "tasks", "settings", "storage"]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_corner_is_named_and_read_back() {
        let named: Vec<Corner> = CORNERS.into_iter().map(Corner::named).collect();
        assert_eq!(named[0], Corner { top: false, left: false });
        assert_eq!(named[1], Corner { top: false, left: true });
        assert_eq!(named[2], Corner { top: true, left: false });
        assert_eq!(named.iter().map(|corner| corner.name()).collect::<Vec<_>>(), CORNERS);
    }

    #[test]
    fn seconds_are_kept_in_bounds() {
        assert_eq!(seconds("5"), Duration::from_secs(5));
        assert_eq!(seconds("0"), Duration::from_secs(1));
        assert_eq!(seconds("90"), Duration::from_secs(30));
        assert_eq!(seconds("soon"), Duration::from_secs(5));
        assert_eq!(seconds("2.5"), Duration::from_millis(2500));
    }

    #[test]
    fn cards_stack_from_the_corner() {
        let corner = Corner { top: false, left: false };
        let first = corner.placement(0).json();
        assert!(first.contains(r#""at":"bottom-right","x":-12,"y":-12,"width":360,"height":98,"input":"clicks""#), "{first}");
        assert!(corner.placement(1).json().contains(r#""y":-116"#));
        let top_left = Corner { top: true, left: true }.placement(2).json();
        assert!(top_left.contains(r#""at":"top-left","x":12,"y":248"#), "{top_left}");
    }

    #[test]
    fn a_card_draws_its_parts() {
        let card = Card {
            surface: "toast-1".into(),
            title: "ana".into(),
            place: "Direct message".into(),
            body: "hello".into(),
            avatar: String::new(),
            image: None,
            channel: 1,
            message: 2,
            shown: Duration::ZERO,
            since: None,
        };
        let json = drawing(&card, 0.5).json();
        assert!(json.contains(r#""text":"A""#), "the initial stands in for the avatar: {json}");
        assert!(json.contains(r#""text":"hello""#));
        assert!(json.contains(r#""rect":[8,94,172,2]"#), "half the bar: {json}");
        let with_image = drawing(&Card { image: Some(9), ..card }, 0.0).json();
        assert!(with_image.contains(r#""image":9"#) && !with_image.contains("#5865f2"));
        assert!(on_close(340.0, 10.0) && !on_close(100.0, 10.0));
    }
}
