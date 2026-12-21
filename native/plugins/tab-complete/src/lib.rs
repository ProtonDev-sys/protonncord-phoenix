//! TabComplete: Discord's code blocks typed in as in an editor. Inside a
//! fenced block, Tab indents to the next stop (or indents the lines
//! selected), Shift+Tab takes a level off, and Enter starts the next line
//! as deep as it should be, closing a Luau block with its `end`. As you
//! type, a list above the message box suggests what may come next: from
//! the language's language server when one is installed (luau-lsp with
//! Roblox's types, clangd, pyright, typescript-language-server,
//! rust-analyzer), or else from the words the plugin knows of the
//! language and the words in the message. Each language's blocks can be
//! switched off, named by other words, or indented by other widths, and
//! the plugin installs luau-lsp, clangd and rust-analyzer itself. Any other
//! server is found in Mason's registry and installed from the settings, or
//! added by its command, for the blocks it is named for.

mod blocks;
mod complete;
mod config;
mod declared;
mod highlight;
mod indent;
mod install;
mod look;
mod lsp;
mod registry;
mod servers;
mod signatures;
mod snippet;
mod text;
mod words;

use blocks::{Block, Language};
use complete::{Item, Menu};
use config::{Config, WIDTHS};
use indent::Style;
use look::Look;
use lsp::{Running, Server, Spec};
use registry::Package;
use servers::Added;
use protoncord_phoenix_api::{
    COMPOSER_CHANGED, COMPOSER_KEY, CONFLICT, ComposerEdit, ComposerEvent, Host, LogLevel, NOT_FOUND, OVERLAY_EVENT_CLICK,
    OVERLAY_EVENT_MOVE, OVERLAY_EVENT_WHEEL, OverlayEvent, PcStr, Plugin, Status, export_plugin,
    options::{Opt, Options, Row},
};
use std::{
    collections::{HashMap, HashSet},
    ffi::c_void,
    sync::{
        Arc, Condvar, Mutex, PoisonError,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};
use text::{Change, Field};

/// How long the theme's look is kept before it is read again, when a list
/// opens.
const LOOK_KEPT: Duration = Duration::from_secs(2);

const TITLE: &str = "TabComplete";
const DESCRIPTION: &str = "Tab, Shift+Tab and Enter indent inside code blocks as an editor does, and suggestions complete what you type, from a language server when one is installed.";
const OPTIONS: &[Opt] = &[
    Opt::section("Suggestions", "In code blocks, above the message box"),
    Opt::switch("suggest", "While typing", "Ctrl+Space shows them any time", true),
    Opt::choice("accept", "Accept with", "Up and Down pick one, Escape closes the list", &["Tab or Enter", "Tab"], "Tab or Enter"),
];
const STORE: &str = "tab-complete";
const SURFACE: &str = "suggestions";

/// The keys taken in a code block, and the ones more taken while the list
/// shows.
const BLOCK_KEYS: [&str; 4] = ["Tab", "Shift+Tab", "Enter", "Ctrl+Space"];
const LIST_KEYS: [&str; 3] = ["Up", "Down", "Escape"];

/// What the message box was last seen holding, and what shows.
#[derive(Default)]
struct State {
    field: Option<Field>,
    menu: Option<Menu>,
    /// The keys taken now.
    keys: Vec<&'static str>,
    /// The version the plugin's own last edit left: it opens no list.
    own: u64,
    /// Whether one of the plugin's edits is being typed: the states on
    /// the way are not the user's typing.
    editing: bool,
    /// A call's arguments being filled in, which Tab goes between.
    snippet: Option<Session>,
}

/// A snippet being filled in: its stops, as byte ranges of the field's
/// text, the one being filled, and the text they are for.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Session {
    stops: Vec<(usize, usize)>,
    at: usize,
    text: String,
}

impl Session {
    /// Follows the field to `now`. A change inside the stop being filled
    /// moves the stops after it; one anywhere else ends the session, as
    /// does one that cannot be told.
    fn follow(&mut self, now: &str) -> bool {
        let old = self.text.as_str();
        if old == now {
            return true;
        }
        let prefix = old.char_indices().zip(now.chars()).find(|((_, a), b)| a != b).map_or(old.len().min(now.len()), |((at, _), _)| at);
        let most = old.len().min(now.len()) - prefix;
        let mut suffix = 0;
        for (a, b) in old.chars().rev().zip(now.chars().rev()) {
            if a != b || suffix + a.len_utf8() > most {
                break;
            }
            suffix += a.len_utf8();
        }
        let (from, to) = (prefix, old.len() - suffix);
        let (start, end) = self.stops[self.at];
        if from < start || to > end {
            return false;
        }
        let moved = |at: usize| (at as isize + now.len() as isize - old.len() as isize).max(0) as usize;
        for (index, stop) in self.stops.iter_mut().enumerate() {
            if index == self.at {
                stop.1 = moved(stop.1);
            } else {
                if stop.0 >= to && stop.0 > from {
                    stop.0 = moved(stop.0);
                }
                if stop.1 >= to && stop.1 > from {
                    stop.1 = moved(stop.1);
                }
            }
        }
        self.text = now.to_owned();
        true
    }
}

/// Servers whose package names are the plugin's own, installed from their
/// language's settings, and that language.
const BUILT_IN: [(&str, Language); 3] = [("luau-lsp", Language::Luau), ("clangd", Language::C), ("rust-analyzer", Language::Rust)];

/// The most servers a search shows.
const MOST_FOUND: usize = 8;

/// The settings page's search of Mason's registry, and the server it shows.
#[derive(Default)]
struct Finder {
    packages: Option<Arc<Vec<Package>>>,
    loading: bool,
    error: Option<String>,
    query: String,
    /// The names of the servers found, as their rows show.
    found: Vec<String>,
    /// The added server whose rows show; past the last, adding one's own.
    chosen: usize,
    command: String,
    words: String,
    /// How adding one's own went.
    told: Option<String>,
}

/// Suggestions to find, for the field as it was.
struct Job {
    field: Field,
    forced: bool,
}

struct Shared {
    host: Host,
    options: Options,
    config: Mutex<Config>,
    state: Mutex<State>,
    job: Mutex<Option<Job>>,
    woken: Condvar,
    stopping: AtomicBool,
    /// The servers running, by their keys.
    servers: Mutex<HashMap<String, Arc<Running>>>,
    /// Servers that were not found, until the page or an install changes.
    missing: Mutex<HashSet<String>>,
    /// What an install under way is doing, or how the last one ended.
    installing: Mutex<HashMap<String, String>>,
    finder: Mutex<Finder>,
    /// The language whose settings the page shows.
    picked: Mutex<Language>,
    /// The theme's look, and when it was read.
    look: Mutex<Option<(Instant, Look)>>,
}

/// What a change to the field was: some text typed at the caret, or some
/// taken away just before it.
#[derive(Debug, PartialEq, Eq)]
enum Typed {
    Inserted(String),
    Deleted,
}

fn typed(previous: Option<&Field>, now: &Field) -> Option<Typed> {
    let previous = previous?;
    if !previous.collapsed() || !now.collapsed() {
        return None;
    }
    let (old, new) = (&previous.text, &now.text);
    if new.len() > old.len() {
        let added = new.len() - old.len();
        if now.start != previous.start + added
            || new.get(..previous.start) != old.get(..previous.start)
            || new.get(now.start..) != old.get(previous.start..)
        {
            return None;
        }
        return Some(Typed::Inserted(new.get(previous.start..now.start)?.to_owned()));
    }
    if new.len() < old.len() {
        let removed = old.len() - new.len();
        if now.start + removed != previous.start
            || new.get(..now.start) != old.get(..now.start)
            || new.get(now.start..) != old.get(previous.start..)
        {
            return None;
        }
        return Some(Typed::Deleted);
    }
    None
}

/// The line and UTF-16 column of `at` in `code`, as the protocol counts.
fn position(code: &str, at: usize) -> (usize, usize) {
    let before = &code[..at];
    let line = before.matches('\n').count();
    let column = before.rsplit('\n').next().unwrap_or("").encode_utf16().count();
    (line, column)
}

impl Shared {
    fn config(&self) -> Config {
        self.config.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }

    /// The code block the caret is in and its language, if the plugin
    /// works there.
    fn place(&self, field: &Field) -> Option<(Block, Language)> {
        let block = blocks::at(&field.text, field.end)?;
        let language = self.config().language(&block.word)?;
        Some((block, language))
    }

    // -----------------------------------------------------------------
    // The list.

    fn show(&self, state: &State) {
        let Ok(overlay) = self.host.overlay() else { return };
        let (Some(menu), Some(place)) = (state.menu.as_ref(), state.field.as_ref().and_then(|field| field.place)) else {
            let _ = overlay.hide(SURFACE);
            return;
        };
        // How far into its line the word starts, for the list to open
        // under it.
        let column = state.field.as_ref().map_or(0, |field| {
            let start = menu.start.min(field.text.len());
            field.text.get(text::line_start(&field.text, start)..start).map_or(0, |line| line.chars().count())
        });
        let _ = overlay.show(SURFACE, &menu.placement(place, column));
        let _ = overlay.draw(SURFACE, &menu.drawing());
    }

    fn close(&self, state: &mut State) {
        if state.menu.take().is_some()
            && let Ok(overlay) = self.host.overlay()
        {
            let _ = overlay.hide(SURFACE);
        }
    }

    /// Takes the keys the plugin needs where the caret is.
    fn claim(&self, state: &mut State, in_block: bool) {
        let mut keys: Vec<&'static str> = Vec::new();
        if in_block {
            keys.extend(BLOCK_KEYS);
            if state.menu.is_some() {
                keys.extend(LIST_KEYS);
            }
        }
        if keys != state.keys {
            match self.host.composer().and_then(|composer| composer.set_keys(&keys)) {
                Ok(()) => {
                    let told = if keys.is_empty() { "gave back its keys".to_owned() } else { format!("took {}", keys.join(", ")) };
                    self.host.log(LogLevel::DEBUG, &told);
                    state.keys = keys;
                }
                Err(status) => self.host.log(LogLevel::WARN, &format!("the keys could not be taken: status {status}")),
            }
        }
    }

    // -----------------------------------------------------------------
    // The message box.

    fn on_composer(&self, event: &ComposerEvent<'_>) {
        let field = Field::parse(event.json);
        match event.kind {
            COMPOSER_CHANGED => self.changed(field),
            COMPOSER_KEY => self.key(event.key, field),
            _ => {}
        }
    }

    fn changed(&self, field: Option<Field>) {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let previous = std::mem::replace(&mut state.field, field.clone());
        let Some(field) = field else {
            state.snippet = None;
            self.close(&mut state);
            return;
        };
        let place = self.place(&field);
        if state.editing {
            return;
        }
        if state.snippet.as_mut().is_some_and(|session| !session.follow(&field.text)) {
            state.snippet = None;
        }
        if place.is_none() || !field.collapsed() || field.version == state.own {
            self.close(&mut state);
            self.claim(&mut state, place.is_some());
            return;
        }
        let Some((block, language)) = place else { return };
        let context = complete::context(&field.text, field.start, &block, language);
        let change = typed(previous.as_ref(), &field);
        // The same word, typed on or taken back: the list matches again.
        if let Some(menu) = state.menu.as_mut()
            && menu.start == context.start
            && menu.context.place == context.place
            && change.is_some()
        {
            menu.retype(&context.typed);
            if menu.is_empty() {
                self.close(&mut state);
            } else {
                self.show(&state);
            }
            self.claim(&mut state, true);
            return;
        }
        self.close(&mut state);
        self.claim(&mut state, true);
        let starts = match change {
            Some(Typed::Inserted(inserted)) => {
                !inserted.contains('\n')
                    && (inserted.chars().last().is_some_and(text::is_word) && !context.typed.is_empty()
                        || context.trigger().is_some())
            }
            _ => false,
        };
        if starts && self.options.on("suggest") {
            drop(state);
            self.queue(Job { field, forced: false });
        }
    }

    fn queue(&self, job: Job) {
        *self.job.lock().unwrap_or_else(PoisonError::into_inner) = Some(job);
        self.woken.notify_all();
    }

    fn key(&self, key: &str, field: Option<Field>) {
        let Some(field) = field else { return };
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        state.field = Some(field.clone());
        let enter_accepts = self.options.text("accept") != "Tab";
        if state.menu.is_some() {
            match key {
                "Up" | "Down" => {
                    if let Some(menu) = state.menu.as_mut() {
                        menu.step(if key == "Up" { -1 } else { 1 });
                    }
                    self.show(&state);
                    return;
                }
                "Escape" => {
                    self.close(&mut state);
                    self.claim(&mut state, true);
                    return;
                }
                "Tab" => return self.accept(state, None),
                "Enter" if enter_accepts => return self.accept(state, None),
                _ => {}
            }
        }
        let place = self.place(&field);
        if key == "Ctrl+Space" {
            if place.is_some() && field.collapsed() {
                drop(state);
                self.queue(Job { field, forced: true });
            }
            return;
        }
        let Some((block, language)) = place else {
            // Taken just as the caret left a block: Phoenix has it after all.
            drop(state);
            self.press(&field, key);
            return;
        };
        if matches!(key, "Tab" | "Shift+Tab")
            && let Some(mut session) = state.snippet.take()
            && session.follow(&field.text)
            && field.start >= session.stops[session.at].0
            && field.end <= session.stops[session.at].1
        {
            let next = if key == "Tab" { session.at + 1 } else { session.at.saturating_sub(1) };
            let (start, end) = session.stops[next];
            // The last stop is where the caret ends: the session with it.
            if next + 1 < session.stops.len() {
                session.at = next;
                state.snippet = Some(session);
            }
            self.close(&mut state);
            drop(state);
            let change = Change { start: field.end, end: field.end, text: String::new(), caret: start };
            self.apply(&field, &change, end - start);
            return;
        }
        let setup = self.config().setup(language).clone();
        let style = Style { width: setup.width, close_luau: setup.close_end };
        let change = match key {
            "Tab" => Some(indent::tab(&field.text, &block, field.start, field.end, style)),
            "Shift+Tab" => indent::untab(&field.text, &block, field.start, field.end, style),
            "Enter" => Some(indent::enter(&field.text, &block, field.start, field.end, style)),
            _ => {
                drop(state);
                self.press(&field, key);
                return;
            }
        };
        self.close(&mut state);
        drop(state);
        if let Some(change) = change {
            self.apply(&field, &change, 0);
        }
    }

    fn press(&self, field: &Field, key: &str) {
        if matches!(key, "Ctrl+Space") {
            return;
        }
        if let Err(status) = self.host.composer().and_then(|composer| composer.press(field.version, key)) {
            self.host.log(LogLevel::WARN, &format!("{key} could not be given back: status {status}"));
        }
    }

    /// Makes `change` to the field as it was, leaving `select` bytes after
    /// the caret selected.
    fn apply(&self, field: &Field, change: &Change, select: usize) {
        let Ok(composer) = self.host.composer() else { return };
        let (start, end, caret) = change.units(&field.text);
        let after = change.apply(&field.text);
        let select = text::units(&after, change.caret + select) - caret;
        let edit = ComposerEdit { version: field.version, start, end, text: &change.text, caret, select };
        self.state.lock().unwrap_or_else(PoisonError::into_inner).editing = true;
        match composer.edit(&edit) {
            Ok(()) => {}
            Err(CONFLICT) => self.host.log(LogLevel::INFO, "the message changed before an edit; it was left alone"),
            Err(status) => self.host.log(LogLevel::WARN, &format!("an edit was not made: status {status}")),
        }
        // What the edit left is the plugin's own doing.
        let now = composer.read().ok().and_then(|json| Field::parse(&json));
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        state.editing = false;
        if let Some(now) = now {
            if state.snippet.as_mut().is_some_and(|session| !session.follow(&now.text)) {
                state.snippet = None;
            }
            state.own = now.version;
            let in_block = self.place(&now).is_some();
            state.field = Some(now);
            self.claim(&mut state, in_block);
        }
    }

    /// Puts the picked suggestion, or row `row`, in place of the word typed.
    fn accept(&self, mut state: std::sync::MutexGuard<'_, State>, row: Option<usize>) {
        let (Some(field), Some(menu)) = (state.field.clone(), state.menu.take()) else { return };
        if let Ok(overlay) = self.host.overlay() {
            let _ = overlay.hide(SURFACE);
        }
        let item = row.and_then(|row| menu.shown.get(row)).or_else(|| menu.picked()).cloned();
        let caret = field.start;
        self.claim(&mut state, true);
        drop(state);
        let Some(item) = item else { return };
        if menu.start > caret || !field.collapsed() {
            return;
        }
        // A call is typed with its arguments to fill in, unless its
        // brackets are there already.
        let snippet = item.snippet.as_deref().filter(|_| !field.text[caret..].starts_with('('));
        let (text, stops) = match snippet {
            Some(snippet) => {
                let expanded = snippet::expand(snippet);
                (expanded.text, expanded.stops)
            }
            None => (item.insert.clone(), Vec::new()),
        };
        let stops: Vec<(usize, usize)> = stops.iter().map(|(start, end)| (menu.start + start, menu.start + end)).collect();
        let (to, select) = stops.first().map_or((menu.start + text.len(), 0), |(start, end)| (*start, end - start));
        let change = Change { start: menu.start, end: caret, text, caret: to };
        let expected = change.apply(&field.text);
        self.apply(&field, &change, select);
        if stops.len() > 1 {
            let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
            if state.field.as_ref().is_some_and(|now| now.text == expected) {
                state.snippet = Some(Session { stops, at: 0, text: expected });
            }
        }
    }

    fn on_overlay(&self, event: &OverlayEvent<'_>) {
        if event.surface != SURFACE {
            return;
        }
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let Some(menu) = state.menu.as_mut() else { return };
        match event.kind {
            OVERLAY_EVENT_CLICK => {
                let Some(row) = event.point().and_then(|(_, y)| menu.row_at(y)) else { return };
                self.accept(state, Some(row));
            }
            OVERLAY_EVENT_WHEEL => {
                menu.scroll(event.delta() < 0);
                self.show(&state);
            }
            OVERLAY_EVENT_MOVE if event.point().is_some_and(|(_, y)| menu.hover(y)) => self.show(&state),
            _ => {}
        }
    }

    // -----------------------------------------------------------------
    // Finding suggestions, on a thread of the plugin's.

    fn work(self: Arc<Self>) {
        loop {
            let job = {
                let mut job = self.job.lock().unwrap_or_else(PoisonError::into_inner);
                loop {
                    if self.stopping.load(Ordering::Acquire) {
                        return;
                    }
                    if let Some(taken) = job.take() {
                        break taken;
                    }
                    job = self.woken.wait(job).unwrap_or_else(PoisonError::into_inner);
                }
            };
            self.suggest(job);
        }
    }

    fn suggest(&self, job: Job) {
        let Some((block, language)) = self.place(&job.field) else { return };
        let field = &job.field;
        let context = complete::context(&field.text, field.start, &block, language);
        let config = self.config();
        let message = complete::Message::read(&field.text, |block| config.language(&block.word), language, field.start);
        let mut pool = complete::known(language, &context, &message);
        let setup = config.setup(language);
        // A server added for the block's name, before the language's own.
        let chosen = self.host.data_dir().ok().and_then(|folder| match config.added_for(&block.word) {
            Some(added) => Some((added.spec(&folder), servers::language_of(&block.word))),
            None if setup.server => Server::of(language)
                .map(|server| (server.spec(&folder, language), (language.lsp_id().to_owned(), language.extension().to_owned()))),
            None => None,
        });
        if let Some((spec, (language_id, extension))) = chosen
            && let Some(running) = self.server(spec)
        {
            let code = &field.text[block.start..block.end];
            let at = position(code, field.start - block.start);
            let kind = (language_id.as_str(), extension.as_str());
            if let Some(found) = running.complete("message", kind, code, at, context.trigger(), Duration::from_millis(1500))
                && !found.is_empty()
            {
                let mut items: Vec<Item> = found
                    .into_iter()
                    .map(|found| {
                        Item {
                            label: found.label,
                            insert: found.insert,
                            kind: found.kind,
                            detail: found.detail,
                            filter: found.filter,
                            sort: found.sort,
                            snippet: found.snippet,
                        }
                        .signed(language, &context)
                    })
                    .collect();
                if matches!(context.place, complete::Place::Code | complete::Place::Member) {
                    message.add_to(&mut items, &context, language);
                }
                pool = items;
            }
        }
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        if state.editing {
            return;
        }
        // The field may have moved on while the server answered: the list
        // is for the word typed now, if it is still the same word.
        let Some(now) = state.field.clone() else { return };
        if !now.collapsed() {
            return;
        }
        let Some((block, language)) = self.place(&now) else { return };
        let current = complete::context(&now.text, now.start, &block, language);
        if current.start != context.start || current.place != context.place {
            return;
        }
        let menu = Menu::new(pool, current, self.look());
        if menu.is_empty() || (!job.forced && !self.options.on("suggest")) {
            self.close(&mut state);
        } else {
            state.menu = Some(menu);
            self.show(&state);
        }
        self.claim(&mut state, true);
    }

    /// The theme's look, read again when it is older than `LOOK_KEPT`.
    fn look(&self) -> Look {
        let mut kept = self.look.lock().unwrap_or_else(PoisonError::into_inner);
        match kept.as_ref() {
            Some((read, look)) if read.elapsed() < LOOK_KEPT => look.clone(),
            _ => {
                let look = Look::read(self.host);
                *kept = Some((Instant::now(), look.clone()));
                look
            }
        }
    }

    /// Whether an install of the server `key` is under way.
    fn busy(&self, key: &str) -> bool {
        self.installing.lock().unwrap_or_else(PoisonError::into_inner).get(key).is_some_and(|told| told.ends_with('…'))
    }

    /// The language server `spec` starts, started if it is not running.
    fn server(&self, spec: Spec) -> Option<Arc<Running>> {
        if self.busy(&spec.key) {
            return None;
        }
        let mut servers = self.servers.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(running) = servers.get(&spec.key) {
            if running.is_alive() {
                return Some(Arc::clone(running));
            }
            servers.remove(&spec.key);
        }
        if self.missing.lock().unwrap_or_else(PoisonError::into_inner).contains(&spec.key) {
            return None;
        }
        let (key, program) = (spec.key.clone(), spec.program.clone());
        match Running::start(self.host, spec) {
            Ok(running) => {
                self.host.log(LogLevel::INFO, &format!("started {program}"));
                servers.insert(key, Arc::clone(&running));
                drop(servers);
                self.publish();
                Some(running)
            }
            Err(NOT_FOUND) => {
                self.missing.lock().unwrap_or_else(PoisonError::into_inner).insert(key);
                drop(servers);
                self.publish();
                None
            }
            Err(status) => {
                self.host.log(LogLevel::WARN, &format!("{program} did not start: status {status}"));
                None
            }
        }
    }

    fn stop_server(&self, key: &str) {
        if let Some(running) = self.servers.lock().unwrap_or_else(PoisonError::into_inner).remove(key) {
            running.stop();
        }
    }

    fn is_running(&self, key: &str) -> bool {
        self.servers.lock().unwrap_or_else(PoisonError::into_inner).get(key).is_some_and(|running| running.is_alive())
    }

    // -----------------------------------------------------------------
    // The settings page.

    fn save(&self) {
        let json = self.config().json().to_string();
        let saved = self.host.storage().and_then(|storage| {
            let mut write = storage.begin_write(STORE)?;
            write.put(b"languages", json.as_bytes())?;
            write.commit()
        });
        if saved.is_err() {
            self.options.set_notice("Your languages' settings could not be saved.");
        }
    }

    fn load(&self) {
        let kept = self
            .host
            .storage()
            .and_then(|storage| storage.begin_read(STORE)?.get(b"languages"))
            .ok()
            .flatten()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok());
        if let Some(kept) = kept {
            *self.config.lock().unwrap_or_else(PoisonError::into_inner) = Config::from_json(&kept);
        }
    }

    /// How the language server for `server` stands, for its row.
    fn server_status(&self, server: Server) -> (String, Option<String>) {
        let folder = self.host.data_dir().ok();
        let ours = folder.as_deref().and_then(|folder| install::installed(folder, server));
        let running = self.is_running(server.program());
        let missing = self.missing.lock().unwrap_or_else(PoisonError::into_inner).contains(server.program());
        if let Some(told) = self.installing.lock().unwrap_or_else(PoisonError::into_inner).get(server.program()) {
            return (told.clone(), ours);
        }
        let status = match (&ours, running, missing) {
            (_, true, _) => "Running".to_owned(),
            (Some(version), false, _) => format!("{version}, installed by the plugin"),
            (None, false, true) => "Not installed".to_owned(),
            (None, false, false) => "Starts in the first block that needs it".to_owned(),
        };
        (status, ours)
    }

    fn publish(&self) {
        let picked = *self.picked.lock().unwrap_or_else(PoisonError::into_inner);
        let config = self.config();
        let setup = config.setup(picked);
        let mut rows = vec![
            Row::Section { title: "Code blocks".into(), subtitle: "Pick a language to set how its blocks work".into() },
            Row::Choice {
                id: "lang".into(),
                title: "Language".into(),
                subtitle: String::new(),
                options: Language::ALL.iter().map(|language| language.name().to_owned()).collect(),
                chosen: Language::ALL.iter().position(|language| *language == picked).unwrap_or(0),
            },
            Row::Switch {
                id: "lang.on".into(),
                title: "On".into(),
                subtitle: if picked == Language::Other {
                    "In blocks that name no language, or one not listed".into()
                } else {
                    format!("Tab, Enter and suggestions in {} blocks", picked.name())
                },
                checked: setup.on,
            },
        ];
        if picked != Language::Other {
            rows.push(Row::Input {
                id: "lang.words".into(),
                title: "Block names".into(),
                subtitle: "The words after ``` that mean this language".into(),
                value: setup.words.join(" "),
                secret: false,
            });
        }
        rows.push(Row::Choice {
            id: "lang.width".into(),
            title: "Indent".into(),
            subtitle: String::new(),
            options: WIDTHS.iter().map(|width| format!("{width} spaces")).collect(),
            chosen: WIDTHS.iter().position(|width| *width == setup.width).unwrap_or(2),
        });
        if picked == Language::Luau {
            rows.push(Row::Switch {
                id: "lang.end".into(),
                title: "Close blocks".into(),
                subtitle: "Enter after then, do or function writes the end".into(),
                checked: setup.close_end,
            });
        }
        if let Some(server) = Server::of(picked) {
            let (status, ours) = self.server_status(server);
            rows.push(Row::Section { title: "Language server".into(), subtitle: server.program().into() });
            rows.push(Row::Switch {
                id: "lang.server".into(),
                title: "Use it".into(),
                subtitle: status,
                checked: setup.server,
            });
            if install::can_install(server) {
                let busy = self.busy(server.program());
                rows.push(Row::Button {
                    id: "lang.install".into(),
                    title: if ours.is_some() { "Update".into() } else { "Install".into() },
                    subtitle: if picked == Language::Luau {
                        "The latest release from GitHub, with Roblox's types, into the plugin's folder".into()
                    } else {
                        "The latest release from GitHub, into the plugin's folder".into()
                    },
                    label: if busy { "Working…".into() } else if ours.is_some() { "Update".into() } else { "Install".into() },
                });
                if ours.is_some() {
                    rows.push(Row::Button {
                        id: "lang.remove".into(),
                        title: "Remove".into(),
                        subtitle: "Deletes the plugin's copy".into(),
                        label: "Remove".into(),
                    });
                }
            } else {
                rows.push(Row::Text { title: "Install it yourself".into(), subtitle: server.how_to_get().into() });
            }
        }
        self.server_rows(&config, &mut rows);
        let _ = self.options.set_extra(rows);
    }

    /// How an added server stands, for its row.
    fn added_status(&self, added: &Added) -> String {
        let key = added.key();
        if let Some(told) = self.installing.lock().unwrap_or_else(PoisonError::into_inner).get(&key) {
            return told.clone();
        }
        let blocks = added.words.first().map_or_else(String::new, |word| format!("{word} "));
        if !added.on {
            "Off".into()
        } else if self.is_running(&key) {
            "Running".into()
        } else if self.missing.lock().unwrap_or_else(PoisonError::into_inner).contains(&key) {
            format!("{} was not found", added.program)
        } else if added.version.is_empty() {
            format!("Starts in the first {blocks}block")
        } else {
            format!("{}, starts in the first {blocks}block", added.version)
        }
    }

    /// The rows of the servers the user can add: a search of Mason's
    /// registry, what it found, and the server picked from those added.
    fn server_rows(&self, config: &Config, rows: &mut Vec<Row>) {
        let finder = self.finder.lock().unwrap_or_else(PoisonError::into_inner);
        rows.push(Row::Section { title: "More language servers".into(), subtitle: "Find one in Mason's registry, or add your own".into() });
        let searched = match (&finder.packages, finder.loading, &finder.error) {
            (_, true, _) => "Loading Mason's registry…".to_owned(),
            (None, false, Some(error)) => format!("Mason's registry could not be loaded: {error}"),
            (Some(_), false, _) if !finder.query.is_empty() && finder.found.is_empty() => format!("Nothing to install for “{}”", finder.query),
            _ => "A name or a language, as zig or yaml, then Enter".to_owned(),
        };
        rows.push(Row::Input { id: "find".into(), title: "Find a server".into(), subtitle: searched, value: finder.query.clone(), secret: false });
        let packages = finder.packages.as_deref().map_or(&[][..], Vec::as_slice);
        for (index, name) in finder.found.iter().enumerate() {
            let Some(package) = packages.iter().find(|package| package.name == *name) else { continue };
            let key = format!("added:{name}");
            let kept = config.servers.iter().find(|added| added.name == *name);
            let built_in = BUILT_IN.iter().any(|(built_in, _)| built_in == name);
            let label = if self.busy(&key) {
                "Installing…"
            } else if built_in {
                "Built in"
            } else {
                match kept {
                    Some(kept) if kept.version == package.version => "Installed",
                    Some(_) => "Update",
                    None => "Install",
                }
            };
            let about: String = package.description.chars().take(90).collect();
            let about = if about.len() < package.description.len() { format!("{}…", about.trim_end()) } else { about };
            let source = package.plan.as_ref().map_or("", |plan| plan.source());
            let subtitle = match self.installing.lock().unwrap_or_else(PoisonError::into_inner).get(&key) {
                Some(told) => told.clone(),
                None if built_in => "Installed from its language above".to_owned(),
                None => format!("{} · {source} {} · {about}", package.languages.join(", "), package.version),
            };
            rows.push(Row::Button { id: format!("found.{index}"), title: name.clone(), subtitle, label: label.into() });
        }
        if !config.servers.is_empty() {
            let mut options: Vec<String> = config.servers.iter().map(|added| added.name.clone()).collect();
            options.push("Add your own…".into());
            rows.push(Row::Choice {
                id: "srv".into(),
                title: "Your servers".into(),
                subtitle: String::new(),
                options,
                chosen: finder.chosen.min(config.servers.len()),
            });
        }
        if let Some(added) = config.servers.get(finder.chosen) {
            rows.push(Row::Switch { id: "srv.on".into(), title: "Use it".into(), subtitle: self.added_status(added), checked: added.on });
            rows.push(Row::Input {
                id: "srv.words".into(),
                title: "Block names".into(),
                subtitle: "The words after ``` it serves, before their language's own server".into(),
                value: added.words.join(" "),
                secret: false,
            });
            rows.push(Row::Input {
                id: "srv.args".into(),
                title: "Started with".into(),
                subtitle: format!("What follows {} when it starts", added.program),
                value: added.arguments.join(" "),
                secret: false,
            });
            let newer = added
                .package
                .as_ref()
                .and_then(|name| packages.iter().find(|package| package.name == *name))
                .filter(|package| package.version != added.version);
            if let Some(newer) = newer {
                rows.push(Row::Button {
                    id: "srv.update".into(),
                    title: "Update".into(),
                    subtitle: format!("To {}, from Mason's registry", newer.version),
                    label: if self.busy(&added.key()) { "Working…".into() } else { "Update".into() },
                });
            }
            rows.push(Row::Button {
                id: "srv.remove".into(),
                title: "Remove".into(),
                subtitle: if added.home.is_some() {
                    "Deletes it, and gives back what it was allowed".into()
                } else {
                    "Gives back what it was allowed".into()
                },
                label: "Remove".into(),
            });
        } else {
            rows.push(Row::Input {
                id: "own.command".into(),
                title: "Your own server".into(),
                subtitle: "The program on PATH and what it is started with, as gopls serve".into(),
                value: finder.command.clone(),
                secret: false,
            });
            rows.push(Row::Input {
                id: "own.words".into(),
                title: "Block names".into(),
                subtitle: "The words after ``` it serves, as go golang".into(),
                value: finder.words.clone(),
                secret: false,
            });
            rows.push(Row::Button {
                id: "own.add".into(),
                title: "Add it".into(),
                subtitle: finder.told.clone().unwrap_or_else(|| "You are asked to let the plugin run it".into()),
                label: "Add".into(),
            });
        }
    }

    /// Searches the registry for what was typed, loading it first.
    fn find(self: &Arc<Self>, query: String) {
        let mut finder = self.finder.lock().unwrap_or_else(PoisonError::into_inner);
        finder.query = query.trim().chars().take(80).collect();
        let found = |packages: &[Package], query: &str| -> Vec<String> {
            registry::search(packages, query, MOST_FOUND).iter().map(|package| package.name.clone()).collect()
        };
        match finder.packages.clone() {
            Some(packages) => finder.found = found(&packages, &finder.query),
            None if finder.loading || finder.query.is_empty() => {}
            None => {
                finder.loading = true;
                let shared = Arc::clone(self);
                let _ = std::thread::Builder::new().name("tab-complete-registry".into()).spawn(move || {
                    let loaded = servers::registry(shared.host);
                    {
                        let mut finder = shared.finder.lock().unwrap_or_else(PoisonError::into_inner);
                        finder.loading = false;
                        match loaded {
                            Ok(packages) => {
                                finder.found = found(&packages, &finder.query);
                                finder.packages = Some(Arc::new(packages));
                                finder.error = None;
                            }
                            Err(error) => {
                                shared.host.log(LogLevel::WARN, &format!("Mason's registry was not loaded: {error}"));
                                finder.error = Some(error);
                            }
                        }
                    }
                    shared.publish();
                });
            }
        }
    }

    /// The registry's package `name`, when it is loaded.
    fn package(&self, name: &str) -> Option<Package> {
        let finder = self.finder.lock().unwrap_or_else(PoisonError::into_inner);
        finder.packages.as_ref()?.iter().find(|package| package.name == name).cloned()
    }

    /// Installs a server from the registry on a thread of its own, which
    /// first asks the user to allow what it runs.
    fn install_package(self: &Arc<Self>, package: Package) {
        let key = format!("added:{}", package.name);
        {
            let mut installing = self.installing.lock().unwrap_or_else(PoisonError::into_inner);
            if installing.get(&key).is_some_and(|told| told.ends_with('…')) {
                return;
            }
            installing.insert(key.clone(), "Starting…".to_owned());
        }
        self.publish();
        let shared = Arc::clone(self);
        let _ = std::thread::Builder::new().name("tab-complete-install".into()).spawn(move || {
            shared.stop_server(&key);
            let told = |what: &str| {
                shared.installing.lock().unwrap_or_else(PoisonError::into_inner).insert(key.clone(), format!("{what}…"));
                shared.publish();
            };
            let ended = match servers::install(shared.host, &package, &told) {
                Ok(added) => {
                    shared.host.log(LogLevel::INFO, &format!("installed {} {}", package.name, package.version));
                    let at = shared.config.lock().unwrap_or_else(PoisonError::into_inner).add(added);
                    shared.finder.lock().unwrap_or_else(PoisonError::into_inner).chosen = at;
                    shared.save();
                    format!("{} installed", package.version)
                }
                Err(error) => {
                    shared.host.log(LogLevel::WARN, &format!("{} was not installed: {error}", package.name));
                    format!("Not installed: {error}")
                }
            };
            shared.missing.lock().unwrap_or_else(PoisonError::into_inner).remove(&key);
            shared.installing.lock().unwrap_or_else(PoisonError::into_inner).insert(key, ended);
            shared.publish();
        });
    }

    /// Adds the user's own server, on a thread of its own, which asks them
    /// to allow it.
    fn add_own(self: &Arc<Self>) {
        if self.config().servers.len() >= config::MOST_SERVERS {
            self.finder.lock().unwrap_or_else(PoisonError::into_inner).told = Some("There are as many servers as can be".into());
            return;
        }
        let (command, words) = {
            let mut finder = self.finder.lock().unwrap_or_else(PoisonError::into_inner);
            finder.told = Some("Waiting for you to allow it…".into());
            (finder.command.clone(), config::words(&finder.words))
        };
        let shared = Arc::clone(self);
        let _ = std::thread::Builder::new().name("tab-complete-add".into()).spawn(move || {
            let told = match servers::own(shared.host, &command, &words) {
                Ok(added) => {
                    let key = added.key();
                    shared.stop_server(&key);
                    shared.missing.lock().unwrap_or_else(PoisonError::into_inner).remove(&key);
                    let at = shared.config.lock().unwrap_or_else(PoisonError::into_inner).add(added);
                    shared.save();
                    let mut finder = shared.finder.lock().unwrap_or_else(PoisonError::into_inner);
                    (finder.chosen, finder.command, finder.words) = (at, String::new(), String::new());
                    None
                }
                Err(error) => Some(format!("Not added: {error}")),
            };
            shared.finder.lock().unwrap_or_else(PoisonError::into_inner).told = told;
            shared.publish();
        });
    }

    /// A change to the added server the page shows.
    fn change_added(&self, change: impl FnOnce(&mut Added)) -> bool {
        let chosen = self.finder.lock().unwrap_or_else(PoisonError::into_inner).chosen;
        let mut config = self.config.lock().unwrap_or_else(PoisonError::into_inner);
        let Some(added) = config.servers.get_mut(chosen) else { return false };
        change(added);
        let key = added.key();
        drop(config);
        // It starts again as it is now.
        self.stop_server(&key);
        self.missing.lock().unwrap_or_else(PoisonError::into_inner).remove(&key);
        true
    }

    /// Removes the added server the page shows, on a thread of its own: its
    /// process may take a moment to end before its files can go.
    fn remove_added(self: &Arc<Self>) {
        let chosen = self.finder.lock().unwrap_or_else(PoisonError::into_inner).chosen;
        let config = self.config();
        let Some(added) = config.servers.get(chosen).cloned() else { return };
        let key = added.key();
        {
            let mut installing = self.installing.lock().unwrap_or_else(PoisonError::into_inner);
            if installing.get(&key).is_some_and(|told| told.ends_with('…')) {
                return;
            }
            installing.insert(key.clone(), "Removing…".to_owned());
        }
        self.stop_server(&key);
        let others: Vec<Added> = config.servers.iter().filter(|other| other.name != added.name).cloned().collect();
        let shared = Arc::clone(self);
        let _ = std::thread::Builder::new().name("tab-complete-remove".into()).spawn(move || {
            match servers::remove(shared.host, &added, &others) {
                Ok(()) => {
                    shared.config.lock().unwrap_or_else(PoisonError::into_inner).servers.retain(|kept| kept.name != added.name);
                    shared.installing.lock().unwrap_or_else(PoisonError::into_inner).remove(&key);
                    shared.save();
                    shared.host.log(LogLevel::INFO, &format!("removed {}", added.name));
                }
                Err(error) => {
                    shared.host.log(LogLevel::WARN, &format!("{} was not removed: {error}", added.name));
                    shared.installing.lock().unwrap_or_else(PoisonError::into_inner).insert(key, format!("Not removed: {error}"));
                }
            }
            shared.publish();
        });
    }

    fn setting(self: &Arc<Self>, id: &str, value: u8) {
        let picked = *self.picked.lock().unwrap_or_else(PoisonError::into_inner);
        let mut changed = true;
        match id {
            "lang" => {
                if let Some(language) = Language::ALL.get(usize::from(value)) {
                    *self.picked.lock().unwrap_or_else(PoisonError::into_inner) = *language;
                }
                changed = false;
            }
            "lang.on" => self.config.lock().unwrap_or_else(PoisonError::into_inner).setup_mut(picked).on = value != 0,
            "lang.end" => self.config.lock().unwrap_or_else(PoisonError::into_inner).setup_mut(picked).close_end = value != 0,
            "lang.server" => {
                self.config.lock().unwrap_or_else(PoisonError::into_inner).setup_mut(picked).server = value != 0;
                if let Some(server) = Server::of(picked) {
                    if value == 0 {
                        self.stop_server(server.program());
                    }
                    self.missing.lock().unwrap_or_else(PoisonError::into_inner).remove(server.program());
                }
            }
            "lang.width" => {
                if let Some(width) = WIDTHS.get(usize::from(value)) {
                    self.config.lock().unwrap_or_else(PoisonError::into_inner).setup_mut(picked).width = *width;
                }
            }
            "lang.words" => match self.options.settings().input_text(id, 0) {
                Ok(typed) => self.config.lock().unwrap_or_else(PoisonError::into_inner).setup_mut(picked).words = config::words(&typed),
                Err(_) => changed = false,
            },
            "lang.install" => {
                changed = false;
                if let Some(server) = Server::of(picked) {
                    self.install(server, config_roblox(&self.config()));
                }
            }
            "lang.remove" => {
                changed = false;
                if let Some(server) = Server::of(picked) {
                    self.stop_server(server.program());
                    let told = match install::remove(self.host, server) {
                        Ok(()) => "Removed".to_owned(),
                        Err(error) => error,
                    };
                    self.installing.lock().unwrap_or_else(PoisonError::into_inner).insert(server.program().to_owned(), told);
                }
            }
            "find" => {
                changed = false;
                if let Ok(typed) = self.options.settings().input_text(id, 0) {
                    self.find(typed);
                }
            }
            "srv" => {
                changed = false;
                self.finder.lock().unwrap_or_else(PoisonError::into_inner).chosen = usize::from(value);
            }
            "srv.on" => changed = self.change_added(|added| added.on = value != 0),
            "srv.words" => match self.options.settings().input_text(id, 0) {
                Ok(typed) => changed = self.change_added(|added| added.words = config::words(&typed)),
                Err(_) => changed = false,
            },
            "srv.args" => match self.options.settings().input_text(id, 0) {
                Ok(typed) => {
                    changed = self.change_added(|added| added.arguments = typed.split_whitespace().take(64).map(str::to_owned).collect());
                }
                Err(_) => changed = false,
            },
            "srv.update" => {
                changed = false;
                let chosen = self.finder.lock().unwrap_or_else(PoisonError::into_inner).chosen;
                let package = self.config().servers.get(chosen).and_then(|added| added.package.clone()).and_then(|name| self.package(&name));
                if let Some(package) = package {
                    self.install_package(package);
                }
            }
            "srv.remove" => {
                changed = false;
                self.remove_added();
            }
            "own.command" | "own.words" => {
                changed = false;
                if let Ok(typed) = self.options.settings().input_text(id, 0) {
                    let mut finder = self.finder.lock().unwrap_or_else(PoisonError::into_inner);
                    let typed: String = typed.chars().take(400).collect();
                    if id == "own.command" {
                        finder.command = typed;
                    } else {
                        finder.words = typed;
                    }
                }
            }
            "own.add" => {
                changed = false;
                self.add_own();
            }
            found if found.starts_with("found.") => {
                changed = false;
                let at = found["found.".len()..].parse::<usize>().ok();
                let name = at.and_then(|at| self.finder.lock().unwrap_or_else(PoisonError::into_inner).found.get(at).cloned());
                if let Some(name) = name {
                    if let Some((_, language)) = BUILT_IN.iter().find(|(built_in, _)| *built_in == name) {
                        *self.picked.lock().unwrap_or_else(PoisonError::into_inner) = *language;
                    } else if let Some(package) = self.package(&name) {
                        self.install_package(package);
                    }
                }
            }
            _ => {
                changed = false;
                if self.options.handle(id, value).is_err() {
                    self.options.set_notice("That could not be saved.");
                }
            }
        }
        if changed {
            self.save();
        }
        self.publish();
    }

    /// Installs `server` on a thread of its own, telling the page how it goes.
    fn install(self: &Arc<Self>, server: Server, roblox: bool) {
        let key = server.program().to_owned();
        {
            let mut installing = self.installing.lock().unwrap_or_else(PoisonError::into_inner);
            if installing.get(&key).is_some_and(|told| told.ends_with('…')) {
                return;
            }
            installing.insert(key.clone(), "Starting…".to_owned());
        }
        self.publish();
        let shared = Arc::clone(self);
        let _ = std::thread::Builder::new().name("tab-complete-install".into()).spawn(move || {
            shared.stop_server(&key);
            let told = |what: &str| {
                shared.installing.lock().unwrap_or_else(PoisonError::into_inner).insert(key.clone(), format!("{what}…"));
                shared.publish();
            };
            let result = install::install(shared.host, server, roblox, &told);
            let ended = match result {
                Ok(version) => {
                    shared.host.log(LogLevel::INFO, &format!("installed {} {version}", server.program()));
                    format!("{version} installed")
                }
                Err(error) => {
                    shared.host.log(LogLevel::WARN, &format!("{} was not installed: {error}", server.program()));
                    format!("Not installed: {error}")
                }
            };
            shared.missing.lock().unwrap_or_else(PoisonError::into_inner).remove(&key);
            shared.installing.lock().unwrap_or_else(PoisonError::into_inner).insert(key, ended);
            shared.publish();
        });
    }
}

fn config_roblox(config: &Config) -> bool {
    config.setup(Language::Luau).roblox
}

struct TabComplete {
    shared: Arc<Shared>,
}

impl Plugin for TabComplete {
    fn new(host: Host) -> Result<Self, Status> {
        let options = Options::load(host, OPTIONS)?;
        let shared = Arc::new(Shared {
            host,
            options,
            config: Mutex::new(Config::default()),
            state: Mutex::new(State::default()),
            job: Mutex::new(None),
            woken: Condvar::new(),
            stopping: AtomicBool::new(false),
            servers: Mutex::new(HashMap::new()),
            missing: Mutex::new(HashSet::new()),
            installing: Mutex::new(HashMap::new()),
            finder: Mutex::new(Finder::default()),
            picked: Mutex::new(Language::Luau),
            look: Mutex::new(None),
        });
        Ok(Self { shared })
    }

    fn start(&mut self) -> Result<(), Status> {
        let shared = &self.shared;
        shared.load();
        shared.options.publish(TITLE, DESCRIPTION)?;
        shared.publish();
        let user = (&raw const self.shared).cast_mut().cast();
        // SAFETY: the plugin instance, and the Arc in it, outlive the
        // registration; the host drains events before dropping it.
        unsafe { shared.options.settings().set_handler(Some(on_setting), user)? };
        let working = Arc::clone(shared);
        let _ = std::thread::Builder::new().name("tab-complete-suggest".into()).spawn(move || working.work());
        let overlay = Arc::clone(shared);
        shared.host.overlay()?.set_handler(move |event| overlay.on_overlay(event))?;
        let composer = Arc::clone(shared);
        shared.host.composer()?.set_handler(move |event| composer.on_composer(event))?;
        Ok(())
    }

    fn stop(&mut self) -> Result<(), Status> {
        let shared = &self.shared;
        shared.stopping.store(true, Ordering::Release);
        shared.woken.notify_all();
        if let Ok(composer) = shared.host.composer() {
            let _ = composer.set_keys(&[]);
            let _ = composer.clear_handler();
        }
        if let Ok(overlay) = shared.host.overlay() {
            let _ = overlay.hide(SURFACE);
        }
        for (_, running) in shared.servers.lock().unwrap_or_else(PoisonError::into_inner).drain() {
            running.stop();
        }
        Ok(())
    }
}

unsafe extern "C" fn on_setting(user: *mut c_void, id: PcStr, _channel: u64, value: u8) {
    let _ = std::panic::catch_unwind(|| {
        // SAFETY: the user pointer is the plugin's `Arc<Shared>`.
        let shared = unsafe { &*user.cast::<Arc<Shared>>() };
        if let Ok(id) = unsafe { id.as_str() } {
            shared.setting(id, value);
        }
    });
}

export_plugin! {
    type: TabComplete,
    id: "protonncord.tab-complete",
    name: "TabComplete",
    version: "0.1.0",
    capabilities: ["composer", "overlay", "theme", "settings", "storage", "desktop", "net"]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn field(text: &str, caret: usize) -> Field {
        Field { version: 1, text: text.into(), start: caret, end: caret, place: None }
    }

    #[test]
    fn typing_is_told_from_other_changes() {
        assert_eq!(typed(Some(&field("ab", 1)), &field("axb", 2)), Some(Typed::Inserted("x".into())));
        assert_eq!(typed(Some(&field("ab", 2)), &field("ab.", 3)), Some(Typed::Inserted(".".into())));
        assert_eq!(typed(Some(&field("abc", 2)), &field("ac", 1)), Some(Typed::Deleted));
        // The caret moved, or text came from elsewhere.
        assert_eq!(typed(Some(&field("ab", 2)), &field("ab", 0)), None);
        assert_eq!(typed(Some(&field("ab", 2)), &field("xab", 3)), None);
        assert_eq!(typed(None, &field("ab", 2)), None);
    }

    #[test]
    fn a_snippet_follows_what_is_typed_in_it() {
        // `f(a, b)` with `a` (2..3) being filled, then `b` (5..6), then the end.
        let mut session = Session { stops: vec![(2, 3), (5, 6), (7, 7)], at: 0, text: "f(a, b)".into() };
        assert!(session.follow("f(x, b)"));
        assert!(session.follow("f(xyz, b)"));
        assert_eq!(session.stops, [(2, 5), (7, 8), (9, 9)]);
        assert!(session.follow("f(, b)"));
        assert_eq!(session.stops, [(2, 2), (4, 5), (6, 6)]);
        assert!(session.follow("f(1, b)"));
        assert_eq!(session.stops, [(2, 3), (5, 6), (7, 7)]);
        session.at = 1;
        assert!(session.follow("f(1, value)"));
        assert_eq!(session.stops, [(2, 3), (5, 10), (11, 11)]);
        // A change outside the stop being filled ends it.
        assert!(!session.follow("g(1, value)"));
        let mut session = Session { stops: vec![(2, 3), (4, 4)], at: 0, text: "f(a)".into() };
        assert!(!session.follow("f(a) x"));
    }

    #[test]
    fn positions_count_lines_and_utf16() {
        assert_eq!(position("a\nb😀c", 7), (1, 3));
        assert_eq!(position("abc", 0), (0, 0));
    }
}
