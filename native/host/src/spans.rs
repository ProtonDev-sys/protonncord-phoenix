//! Styled spans in drawn text: a colour, a background, bold, italic, an
//! underline or a line through, for a stretch of the text a renderer gives
//! chat (`protoncord.render`'s `spans`).
//!
//! Phoenix draws every piece of text through GPUI's text system, which
//! shapes a string and its runs of style (`TextRun`s: colour, font,
//! background, underline, strikethrough) into lines: `shape_line` for one
//! line, `shape_text` for wrapped text. Message text reaches `shape_text`
//! through a `StyledText` whose runs Phoenix's markup has already coloured.
//!
//! The host anchors a span in the text it has Phoenix draw: one variation
//! selector, which draws as nothing, after a character beside the span,
//! standing for the span's text, which side of the anchor it is, and its
//! style. Phoenix's markup keeps one variation selector after a letter or
//! a symbol and drops the rest, as it drops Unicode tag characters and most
//! zero-width ones, so an anchor is all a span can put in the text. Both
//! shaping functions are hooked: when the text has an anchor, the runs are
//! split at the edges of the span it stands for and the span's runs get its
//! style, and GPUI shapes those runs instead, for that call only.

use crate::{code, log, settings, sites::Site, theme, tweaks::Tweak};
use iced_x86::{Code, Instruction, Mnemonic, OpKind, Register};
use protoncord_hook::{Image, Pattern};
use std::{
    cell::RefCell,
    collections::{BTreeMap, BTreeSet, HashMap},
    sync::{
        LazyLock, Mutex, OnceLock, PoisonError,
        atomic::{AtomicU8, AtomicUsize, Ordering},
    },
};

pub(crate) const TWEAK: Tweak = Tweak {
    title: "Text spans",
    sites: &["text_shape_line", "text_shape_text"],
    find,
    check,
    install,
};

/// Where `shape_text`'s panic locations point: Discord's fork of GPUI,
/// vendored as `gpui-pre` until 2.0.101652 and as `gpui` from 2.0.101989.
const SOURCES: [&[u8]; 2] = [b"/gpui-pre/src\\text_system.rs", b"/gpui/src\\text_system.rs"];
/// `imul r64, r/m64, 0x5c`: indexing `DecorationRun`s, 0x5c bytes each.
const DECORATION_INDEX: [Pattern; 4] =
    [Pattern::new("48 6B ?? 5C"), Pattern::new("4C 6B ?? 5C"), Pattern::new("49 6B ?? 5C"), Pattern::new("4D 6B ?? 5C")];

/// GPUI's `TextRun`, as both shaping functions read it: the colour (`Hsla`)
/// at +0x00, the font at +0x10 (its weight `f32` at +0x28 and style byte at
/// +0x2c), the length in bytes (`usize`) at +0x40, the strikethrough at
/// +0x48 (colour `Option<Hsla>` tag, colour, thickness at +0x5c), the
/// underline at +0x60 (the same, thickness at +0x74, wavy at +0x78), and the
/// background (`Option<Hsla>`, a byte tag) at +0x7c.
const RUN_SIZE: usize = 0x90;
const RUN_COLOR: usize = 0x00;
const RUN_WEIGHT: usize = 0x10 + 0x28;
const RUN_STYLE: usize = 0x10 + 0x2c;
const RUN_LEN: usize = 0x40;
const RUN_STRIKE: usize = 0x48;
const RUN_STRIKE_THICKNESS: usize = 0x5c;
const RUN_UNDERLINE: usize = 0x60;
const RUN_UNDERLINE_THICKNESS: usize = 0x74;
const RUN_UNDERLINE_WAVY: usize = 0x78;
const RUN_BACKGROUND: usize = 0x7c;
const RUN_BACKGROUND_COLOR: usize = 0x80;
/// The most runs a call is given that the host rewrites.
const MAX_RUNS: usize = 4096;
/// The longest text the host looks for markers in.
const MAX_TEXT: usize = 1 << 20;

/// An anchor is one of the variation selectors VS17 to VS256 (U+E0100 to
/// U+E01EF) after a character, standing for an entry of [`TABLE`]. Its
/// UTF-8 is `F3 A0 84..=87 xx`.
const ANCHOR_FIRST: u32 = 0xe0100;
const ANCHORS: u32 = 240;
const ANCHOR_LEAD: [u8; 2] = [0xf3, 0xa0];

/// Whether any span was marked since Phoenix started: the hooks look at
/// text only once there may be something to find.
static ACTIVE: AtomicU8 = AtomicU8::new(0);
static SHAPE_LINE: AtomicUsize = AtomicUsize::new(0);
static SHAPE_TEXT: AtomicUsize = AtomicUsize::new(0);
static DRAWN: AtomicUsize = AtomicUsize::new(0);

/// How a span is drawn. A colour is `0xRRGGBBAA` or a theme token, looked
/// up when the text is drawn.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Style {
    pub(crate) color: Option<Color>,
    pub(crate) background: Option<Color>,
    pub(crate) bold: bool,
    pub(crate) italic: bool,
    pub(crate) underline: bool,
    pub(crate) strikethrough: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Color {
    Rgba(u32),
    Token(String),
}

impl Color {
    /// A colour as a renderer gives it: a CSS colour, or a theme token's
    /// name such as `text-link`.
    pub(crate) fn parse(text: &str) -> Option<Self> {
        if let Some(rgba) = theme::parse_color(text) {
            return Some(Self::Rgba(rgba));
        }
        let token = text.trim();
        (!token.is_empty() && token.len() <= 64 && token.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-'))
            .then(|| Self::Token(token.to_owned()))
    }

    fn rgba(&self) -> Option<u32> {
        match self {
            Self::Rgba(rgba) => Some(*rgba),
            Self::Token(token) => settings::colour(token),
        }
    }
}

impl Style {
    pub(crate) fn is_empty(&self) -> bool {
        *self == Self::default()
    }
}

/// The spans an anchor stands for: their text and style, in order, each
/// found after the one before it between the anchor before this one (or the
/// start of the text) and this one.
type Spans = Vec<(String, Style)>;

struct Entry {
    spans: Spans,
    /// When it was last given out, to give out the oldest again when full.
    used: u64,
}

/// The spans anchors stand for, by anchor number. When every anchor is in
/// use, the one given out longest ago stands for the next spans; text still
/// shown with it is then drawn with those spans' styles where their text
/// is before it, and plain elsewhere.
struct Table {
    entries: Vec<Entry>,
    clock: u64,
}

static TABLE: Mutex<Table> = Mutex::new(Table { entries: Vec::new(), clock: 0 });

impl Table {
    fn number(&mut self, spans: Spans) -> u32 {
        self.clock += 1;
        let used = self.clock;
        if let Some(at) = self.entries.iter().position(|entry| entry.spans == spans) {
            self.entries[at].used = used;
            return at as u32;
        }
        let entry = Entry { spans, used };
        if self.entries.len() < ANCHORS as usize {
            self.entries.push(entry);
            return self.entries.len() as u32 - 1;
        }
        let at = self.entries.iter().enumerate().min_by_key(|(_, entry)| entry.used).map_or(0, |(at, _)| at);
        self.entries[at] = entry;
        at as u32
    }
}

/// This process's offset into the anchors, so that the variation selectors
/// a message is sent with rarely stand for spans.
fn offset() -> u32 {
    static OFFSET: OnceLock<u32> = OnceLock::new();
    *OFFSET.get_or_init(|| {
        crate::media::random_token()
            .ok()
            .and_then(|token| u32::from_str_radix(&token[..8], 16).ok())
            .unwrap_or_else(std::process::id)
            % ANCHORS
    })
}

fn anchor(number: u32) -> char {
    char::from_u32(ANCHOR_FIRST + (number + offset()) % ANCHORS).unwrap_or('\u{E0100}')
}

fn anchor_number(character: char) -> Option<usize> {
    let code = (character as u32).checked_sub(ANCHOR_FIRST).filter(|&code| code < ANCHORS)?;
    Some(((code + ANCHORS - offset()) % ANCHORS) as usize)
}

/// Whether Phoenix keeps a variation selector after `character`: one that
/// is not a space, a mark or an emoji. Chat's own font draws these; after
/// a character from another font the selector is drawn as a box.
fn takes_anchor(character: char) -> bool {
    character.is_ascii_graphic() && character != '`'
        || (('\u{c0}'..='\u{24f}').contains(&character) && character.is_alphabetic())
}

/// Whether `character` joins the one before it, as a mark or a variation
/// selector does: Phoenix keeps only the first of them after a character.
fn joins(character: char) -> bool {
    matches!(character as u32, 0x300..=0x36f | 0x200c | 0x200d | 0x20d0..=0x20ff | 0xfe00..=0xfe0f | 0xe0100..=0xe01ef)
}

/// Whether an anchor may go at `at` in `text`: at the end of a word, after
/// a character that takes one, not before one that joins it, and not in a
/// link, which would take the anchor into its address.
fn anchor_fits(text: &str, at: usize) -> bool {
    let Some(before) = text[..at].chars().next_back() else { return false };
    if !takes_anchor(before) || text[at..].chars().next().is_some_and(|next| joins(next) || !next.is_whitespace()) {
        return false;
    }
    let word = &text[text[..at].rfind(char::is_whitespace).map_or(0, |space| space + 1)..at];
    !word.contains("://") && !word.to_ascii_lowercase().contains("www.")
}

/// Where the anchor for spans ending on the line `line_start..line_end`
/// goes: the end of the line, where the box a font may draw it as is past
/// the text; else the last end of a word on it. Not inside a span.
fn place(text: &str, line_start: usize, line_end: usize, spans: &[(usize, usize, Style)]) -> Option<usize> {
    let free = |at: usize| !spans.iter().any(|&(start, end, _)| start < at && at < end) && anchor_fits(text, at);
    text[line_start..line_end]
        .char_indices()
        .rev()
        .map(|(at, character)| line_start + at + character.len_utf8())
        .find(|&at| free(at))
}

/// Links' styles by their text. Phoenix draws a link as a text of its own,
/// its address, which an anchor cannot be put in without changing where it
/// goes: a span over a whole link styles every link drawn with its text.
struct Links {
    styles: HashMap<String, (Style, u64)>,
    clock: u64,
}

static LINKS: LazyLock<Mutex<Links>> = LazyLock::new(|| Mutex::new(Links { styles: HashMap::new(), clock: 0 }));
/// The most links styled at once; the one styled longest ago goes first.
const MAX_LINKS: usize = 512;

/// Whether `text` is a whole link, which Phoenix draws as a text of its own.
fn is_link(text: &str) -> bool {
    text.contains("://") && !text.contains(char::is_whitespace)
}

fn style_link(text: &str, style: &Style) {
    let mut links = LINKS.lock().unwrap_or_else(PoisonError::into_inner);
    links.clock += 1;
    let used = links.clock;
    if links.styles.len() >= MAX_LINKS && !links.styles.contains_key(text) {
        let oldest = links.styles.iter().min_by_key(|(_, (_, used))| *used).map(|(text, _)| text.clone());
        if let Some(oldest) = oldest {
            links.styles.remove(&oldest);
        }
    }
    links.styles.insert(text.to_owned(), (style.clone(), used));
}

/// Forgets every link's style: renderers are about to answer again.
pub(crate) fn forget_links() {
    LINKS.lock().unwrap_or_else(PoisonError::into_inner).styles.clear();
}

/// `text` with anchors for `spans` (byte ranges and styles, apart): one at
/// the end of each line any of them ends on, or after the last word on it
/// that may take one. A span over a whole link is kept by the link's text
/// instead. A span with no place for its anchor is left out.
pub(crate) fn mark(text: &str, spans: &[(usize, usize, Style)]) -> String {
    ACTIVE.store(1, Ordering::Release);
    let mut sorted: Vec<&(usize, usize, Style)> = Vec::with_capacity(spans.len());
    for span in spans {
        let covered = &text[span.0..span.1];
        if is_link(covered) {
            style_link(covered, &span.2);
        } else {
            sorted.push(span);
        }
    }
    sorted.sort_by_key(|span| span.0);
    let mut anchors: Vec<(usize, u32)> = Vec::new();
    let mut table = TABLE.lock().unwrap_or_else(PoisonError::into_inner);
    let mut from = 0;
    while from < sorted.len() {
        // The spans ending on the line the next one ends on.
        let end = sorted[from].1;
        let before = &text[..end];
        let line_start = before.strip_suffix('\n').unwrap_or(before).rfind('\n').map_or(0, |at| at + 1);
        let line_end = text[end..].find('\n').map_or(text.len(), |at| end + at);
        let count = sorted[from..].iter().take_while(|span| span.1 <= line_end).count();
        let group = &sorted[from..from + count];
        from += count;
        let Some(at) = place(text, line_start, line_end, spans) else { continue };
        let group: Spans = group.iter().map(|&&(start, end, ref style)| (text[start..end].to_owned(), style.clone())).collect();
        anchors.push((at, table.number(group)));
    }
    drop(table);
    let mut out = String::with_capacity(text.len() + anchors.len() * 4);
    let mut from = 0;
    for (at, number) in anchors {
        out.push_str(&text[from..at]);
        out.push(anchor(number));
        from = at;
    }
    out.push_str(&text[from..]);
    out
}

/// A span found in shaped text: the bytes it covers and its style, or an
/// anchor's (`None`), drawn clear in case a font draws it as a box.
#[derive(Debug, PartialEq, Eq)]
struct Found {
    start: usize,
    end: usize,
    style: Option<Style>,
}

/// The spans the anchors in `text` stand for, and the anchors. An anchor's
/// spans are looked for, in order, between the anchors either side of it.
/// A text that is a styled link is styled whole.
fn find_spans(text: &str) -> Vec<Found> {
    if is_link(text) {
        let links = LINKS.lock().unwrap_or_else(PoisonError::into_inner);
        return links
            .styles
            .get(text)
            .map(|(style, _)| vec![Found { start: 0, end: text.len(), style: Some(style.clone()) }])
            .unwrap_or_default();
    }
    let table = TABLE.lock().unwrap_or_else(PoisonError::into_inner);
    let anchors: Vec<(usize, usize, &Entry)> = memchr::memmem::find_iter(text.as_bytes(), &ANCHOR_LEAD)
        .filter_map(|at| {
            let character = text.get(at..)?.chars().next()?;
            let entry = table.entries.get(anchor_number(character)?)?;
            Some((at, at + character.len_utf8(), entry))
        })
        .collect();
    let mut found: Vec<Found> = Vec::new();
    for (index, &(at, after, entry)) in anchors.iter().enumerate() {
        let mut from = index.checked_sub(1).map_or(0, |before| anchors[before].1);
        let until = anchors.get(index + 1).map_or(text.len(), |next| next.0);
        for (covered, style) in &entry.spans {
            // Before the anchor, else after it; not across it.
            let find = |low: usize, high: usize| {
                text.get(low..high).and_then(|part| part.find(covered.as_str())).map(|start| low + start)
            };
            let start = if from < at { find(from, at) } else { None };
            let Some(start) = start.or_else(|| find(from.max(after), until)) else { break };
            from = start + covered.len();
            found.push(Found { start, end: from, style: Some(style.clone()) });
        }
        found.push(Found { start: at, end: after, style: None });
    }
    found
}

/// The text `text` draws, without its anchors, and each styled stretch of
/// it with its style.
#[cfg(test)]
pub(crate) fn drawn(text: &str) -> (String, Vec<(String, Style)>) {
    let mut found = find_spans(text);
    found.sort_by_key(|span| span.start);
    let styled = found
        .into_iter()
        .filter_map(|span| Some((text[span.start..span.end].to_owned(), span.style?)))
        .collect();
    let plain = text.chars().filter(|&character| anchor_number(character).is_none()).collect();
    (plain, styled)
}

/// `Hsla` of `0xRRGGBBAA`, as four `f32`s' bytes.
fn hsla_bytes(rgba: u32) -> [u8; 16] {
    let [h, s, l] = theme::hsl_of(rgba);
    let a = f32::from(rgba as u8) / 255.0;
    let mut out = [0u8; 16];
    for (index, part) in [h, s, l, a].into_iter().enumerate() {
        out[index * 4..index * 4 + 4].copy_from_slice(&part.to_le_bytes());
    }
    out
}

fn put(run: &mut [u8], at: usize, bytes: &[u8]) {
    run[at..at + bytes.len()].copy_from_slice(bytes);
}

/// Draws `run` (one `TextRun`'s bytes) in `style`, or clear for an anchor.
fn restyle(run: &mut [u8], style: Option<&Style>) {
    let Some(style) = style else {
        put(run, RUN_COLOR + 12, &0f32.to_le_bytes());
        return;
    };
    if let Some(rgba) = style.color.as_ref().and_then(Color::rgba) {
        put(run, RUN_COLOR, &hsla_bytes(rgba));
    }
    if let Some(rgba) = style.background.as_ref().and_then(Color::rgba) {
        run[RUN_BACKGROUND] = 1;
        put(run, RUN_BACKGROUND_COLOR, &hsla_bytes(rgba));
    }
    if style.bold {
        put(run, RUN_WEIGHT, &700f32.to_le_bytes());
    }
    if style.italic {
        run[RUN_STYLE] = 1;
    }
    if style.underline {
        // Some(UnderlineStyle { color: None, thickness: 1, wavy: false }).
        put(run, RUN_UNDERLINE, &0u32.to_le_bytes());
        put(run, RUN_UNDERLINE_THICKNESS, &1f32.to_le_bytes());
        run[RUN_UNDERLINE_WAVY] = 0;
    }
    if style.strikethrough {
        put(run, RUN_STRIKE, &0u32.to_le_bytes());
        put(run, RUN_STRIKE_THICKNESS, &1f32.to_le_bytes());
    }
}

/// `runs` (`TextRun`s, `RUN_SIZE` bytes each) split at the edges of
/// `spans`, each piece styled as the spans over it say. `None` when no
/// span falls on a run.
fn restyled(runs: &[u8], spans: &[Found]) -> Option<Vec<u64>> {
    let count = runs.len() / RUN_SIZE;
    let mut edges = BTreeSet::new();
    for span in spans {
        edges.insert(span.start);
        edges.insert(span.end);
    }
    let mut out: Vec<u64> = Vec::with_capacity((count + edges.len()) * RUN_SIZE / 8);
    let mut start = 0usize;
    let mut touched = false;
    for index in 0..count {
        let run = &runs[index * RUN_SIZE..(index + 1) * RUN_SIZE];
        let len = usize::from_le_bytes(run[RUN_LEN..RUN_LEN + 8].try_into().ok()?);
        let end = start.checked_add(len)?;
        let mut cuts: Vec<usize> = vec![start];
        cuts.extend(edges.range(start + 1..end).copied());
        cuts.push(end);
        for piece in cuts.windows(2) {
            let (from, to) = (piece[0], piece[1]);
            let mut copy = run.to_vec();
            put(&mut copy, RUN_LEN, &(to - from).to_le_bytes());
            for span in spans.iter().filter(|span| span.start <= from && to <= span.end && from < to) {
                restyle(&mut copy, span.style.as_ref());
                touched = true;
            }
            out.extend(copy.chunks(8).map(|word| u64::from_le_bytes(word.try_into().unwrap_or_default())));
        }
        start = end;
    }
    touched.then_some(out)
}

/// The `str` of a GPUI `SharedString`: a tag byte, below 0x18 the length of
/// a string kept inline after it, 0x18 a `&'static str` and 0x19 an
/// `Arc<str>`, each a pointer at +8 and a length at +0x10.
///
/// # Safety
/// `text` must point at a live `SharedString`.
unsafe fn shared_str<'a>(text: *const u8) -> Option<&'a [u8]> {
    if (text as usize) < 0x10000 {
        return None;
    }
    let tag = unsafe { text.read() };
    let (pointer, len) = match tag {
        0..0x18 => (unsafe { text.add(1) }, usize::from(tag)),
        0x18 | 0x19 => {
            let pointer = unsafe { text.add(8).cast::<usize>().read() };
            let len = unsafe { text.add(0x10).cast::<usize>().read() };
            if pointer < 0x10000 {
                return None;
            }
            let pointer = if tag == 0x19 { pointer + 0x10 } else { pointer };
            (pointer as *const u8, len)
        }
        _ => return None,
    };
    (len <= MAX_TEXT).then(|| unsafe { std::slice::from_raw_parts(pointer, len) })
}

thread_local! {
    /// The runs each hook last handed GPUI, one buffer a function: a call
    /// borrows them only until it returns, and neither calls itself.
    static BUFFERS: [RefCell<Vec<u64>>; 2] = const { [RefCell::new(Vec::new()), RefCell::new(Vec::new())] };
}

/// Called at the entry of a shaping function with its text and the stack
/// slot of its runs (`&[TextRun]`: a pointer and a count). Puts restyled
/// runs there when the text has spans.
extern "C" fn filter(text: *const u8, slot: *mut usize, which: usize) {
    let _ = std::panic::catch_unwind(|| {
        // SAFETY: the stub passes the function's own text argument.
        let Some(bytes) = (unsafe { shared_str(text) }) else { return };
        if memchr::memmem::find(bytes, &ANCHOR_LEAD).is_none() && memchr::memmem::find(bytes, b"://").is_none() {
            return;
        }
        let Ok(text) = std::str::from_utf8(bytes) else { return };
        // An anchor whose spans are not found is still drawn clear.
        let spans = find_spans(text);
        if spans.is_empty() {
            return;
        }
        let styled = spans.iter().any(|span| span.style.is_some());
        // SAFETY: the slot is the function's runs argument, a slice.
        let (pointer, count) = unsafe { (slot.read(), slot.add(1).read()) };
        if pointer < 0x10000 || count == 0 || count > MAX_RUNS {
            return;
        }
        // SAFETY: a live `&[TextRun]` the caller passed.
        let runs = unsafe { std::slice::from_raw_parts(pointer as *const u8, count * RUN_SIZE) };
        let Some(new) = restyled(runs, &spans) else { return };
        BUFFERS.with(|buffers| {
            let mut buffer = buffers[which.min(1)].borrow_mut();
            *buffer = new;
            // SAFETY: the slot is the caller's argument, the function's to
            // change; the buffer outlives the call.
            unsafe {
                slot.write(buffer.as_ptr() as usize);
                slot.add(1).write(buffer.len() * 8 / RUN_SIZE);
            }
        });
        if !styled {
            return;
        }
        let drawn = DRAWN.fetch_add(1, Ordering::Relaxed) + 1;
        if drawn <= 3 || drawn.is_multiple_of(1000) {
            log("spans", "INFO", &format!("drew styled spans in text ({drawn} so far)"));
        }
    });
}

macro_rules! entry {
    ($name:ident, $which:literal, $original:ident) => {
        /// Rewrites the runs argument (the fifth and sixth, at `rsp+0x28`
        /// on entry) when the text in `r8` has spans, then continues into
        /// the original with every other argument as it was (the font size
        /// in `xmm3`, the rest on the stack).
        #[unsafe(naked)]
        unsafe extern "C" fn $name() {
            std::arch::naked_asm!(
                "cmp byte ptr [rip + {active}], 0",
                "je 2f",
                "push rcx",
                "push rdx",
                "push r8",
                "push r9",
                "sub rsp, 0x48",
                "movdqu [rsp + 0x30], xmm3",
                "mov rcx, r8",
                // The runs: rsp + 0x48 + 4 pushes + 0x28.
                "lea rdx, [rsp + 0x90]",
                concat!("mov r8d, ", $which),
                "call {filter}",
                "movdqu xmm3, [rsp + 0x30]",
                "add rsp, 0x48",
                "pop r9",
                "pop r8",
                "pop rdx",
                "pop rcx",
                "2:",
                "jmp qword ptr [rip + {original}]",
                active = sym ACTIVE,
                filter = sym filter,
                original = sym $original,
            )
        }
    };
}

entry!(shape_line_entry, 0, SHAPE_LINE);
entry!(shape_text_entry, 1, SHAPE_TEXT);

// ---------------------------------------------------------------------------
// Finding the shaping functions

/// Whether the function at `function` takes `&[TextRun]` as its fifth and
/// sixth arguments: its prologue sets a frame pointer, and it loads the
/// count from the sixth argument's slot and scales it by nine, then by
/// sixteen (0x90 bytes a run).
fn takes_runs(body: &[Instruction]) -> bool {
    let mut pushes = 0usize;
    let mut frame = None;
    let mut base = None;
    for instruction in body.iter().take(16) {
        match instruction.mnemonic() {
            Mnemonic::Push if instruction.op0_kind() == OpKind::Register => pushes += 1,
            Mnemonic::Sub if instruction.op0_register() == Register::RSP && instruction.op1_kind() != OpKind::Register => {
                frame = Some(instruction.immediate(1) as usize);
            }
            Mnemonic::Lea if instruction.op0_register() == Register::RBP && instruction.memory_base() == Register::RSP => {
                base = Some(instruction.memory_displacement64() as usize);
                break;
            }
            _ => {}
        }
    }
    let (Some(frame), Some(base)) = (frame, base) else { return false };
    // rbp = entry rsp - 8 * pushes - frame + base; the runs are at entry rsp + 0x28.
    let Some(runs) = (0x28 + 8 * pushes + frame).checked_sub(base) else { return false };
    let count = runs + 8;
    body.iter().enumerate().any(|(index, instruction)| {
        let loads_count = instruction.code() == Code::Mov_r64_rm64
            && instruction.memory_base() == Register::RBP
            && instruction.memory_index() == Register::None
            && instruction.memory_displacement64() as usize == count;
        if !loads_count {
            return false;
        }
        let held = instruction.op0_register();
        body[index + 1..].iter().take(8).enumerate().any(|(offset, scale)| {
            scale.code() == Code::Lea_r64_m
                && scale.memory_base() == held
                && scale.memory_index() == held
                && scale.memory_index_scale() == 8
                && scale.memory_displacement64() == 0
                && body.get(index + offset + 2).is_some_and(|shift| {
                    shift.mnemonic() == Mnemonic::Shl
                        && shift.op0_register() == scale.op0_register()
                        && shift.op1_kind() == OpKind::Immediate8
                        && shift.immediate8() == 4
                })
        })
    })
}

/// `shape_text`: it lays out each line of the text through a function that
/// names `text_system.rs` in a panic location, and is the one function that
/// calls such a function more than once.
fn find_shape_text(image: &Image) -> Site {
    let sources: Vec<usize> = SOURCES.iter().flat_map(|source| code::source_functions(image, source)).collect();
    if sources.is_empty() {
        return Err("no function names gpui's text_system.rs".into());
    }
    let mut calls: BTreeMap<(usize, usize), usize> = BTreeMap::new();
    for (target, site) in image.call_references(&sources) {
        if let Some((caller, _)) = image.function(site) {
            *calls.entry((caller, target)).or_default() += 1;
        }
    }
    let found: BTreeSet<usize> = calls
        .into_iter()
        .filter(|&(_, count)| count > 1)
        .map(|((caller, _), _)| caller)
        .filter(|&caller| code::function(image, caller).is_some_and(|body| takes_runs(&body)))
        .collect();
    match found.into_iter().collect::<Vec<_>>()[..] {
        [one] => Ok(one),
        ref many => Err(format!("found {} functions that shape wrapped text, not 1", many.len())),
    }
}

/// `shape_line`: besides `shape_text`, the one function that takes
/// `&[TextRun]` and builds `DecorationRun`s (indexed at 0x5c bytes each)
/// in a `SmallVec` of 32 (`cmp len, 0x21`).
fn find_shape_line(image: &Image, shape_text: Option<usize>) -> Site {
    let mut functions = BTreeSet::new();
    for pattern in DECORATION_INDEX {
        for site in image.scan(pattern) {
            if let Some((start, _)) = image.function(site) {
                functions.insert(start);
            }
        }
    }
    let found: Vec<usize> = functions
        .into_iter()
        .filter(|&function| Some(function) != shape_text)
        .filter(|&function| {
            code::function(image, function).is_some_and(|body| {
                takes_runs(&body)
                    && body.iter().any(|instruction| {
                        instruction.mnemonic() == Mnemonic::Cmp
                            && instruction.op1_kind() == OpKind::Immediate8to64
                            && instruction.immediate(1) == 0x21
                    })
            })
        })
        .collect();
    match found[..] {
        [one] => Ok(one),
        _ => Err(format!("found {} functions that shape one line, not 1", found.len())),
    }
}

fn find(image: &Image) -> Vec<Site> {
    let shape_text = find_shape_text(image);
    let shape_line = find_shape_line(image, shape_text.as_ref().ok().copied());
    vec![shape_line, shape_text]
}

/// Whether the function reads a run's length (`dword [reg+0x40]`) and its
/// background tag (`byte [reg+0x7c]`), as `shape_line` does, which pins the
/// `TextRun` layout the host writes.
fn reads_run_layout(body: &[Instruction]) -> bool {
    let reads = |displacement: usize, size: usize| {
        body.iter().any(|instruction| {
            (0..instruction.op_count()).any(|operand| instruction.op_kind(operand) == OpKind::Memory)
                && instruction.memory_index() == Register::None
                && !instruction.is_ip_rel_memory_operand()
                && instruction.memory_displacement64() as usize == displacement
                && instruction.memory_size().size() == size
        })
    };
    reads(RUN_LEN, 4) && reads(RUN_BACKGROUND, 1) && reads(RUN_BACKGROUND_COLOR, 4)
}

fn check(image: &Image, sites: &[usize]) -> Result<(), String> {
    let line = code::function(image, sites[0]).ok_or("shape_line is unreadable")?;
    let text = code::function(image, sites[1]).ok_or("shape_text is unreadable")?;
    if !takes_runs(&line) || !takes_runs(&text) {
        return Err("a shaping function no longer takes its runs where the host puts them".into());
    }
    if !reads_run_layout(&line) {
        return Err("shape_line reads its runs differently".into());
    }
    Ok(())
}

unsafe fn install(image: &Image, sites: &[usize]) -> Result<(), String> {
    // SAFETY: the caller guarantees no thread runs either function; each
    // stub keeps every argument for the original but the runs.
    unsafe {
        let line = protoncord_hook::hook(image, sites[0], shape_line_entry as *const () as usize)?;
        SHAPE_LINE.store(line, Ordering::Release);
        let text = protoncord_hook::hook(image, sites[1], shape_text_entry as *const () as usize)?;
        SHAPE_TEXT.store(text, Ordering::Release);
    }
    Ok(())
}

/// Whether styled spans can be drawn in this Phoenix.
pub(crate) fn installed() -> bool {
    crate::tweaks::status(TWEAK.title).is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(len: usize, color: f32) -> Vec<u8> {
        let mut run = vec![0u8; RUN_SIZE];
        put(&mut run, RUN_COLOR, &color.to_le_bytes());
        put(&mut run, RUN_LEN, &len.to_le_bytes());
        put(&mut run, RUN_UNDERLINE, &2u32.to_le_bytes());
        put(&mut run, RUN_STRIKE, &2u32.to_le_bytes());
        run
    }

    fn runs_of(words: &[u64]) -> Vec<Vec<u8>> {
        let bytes: Vec<u8> = words.iter().flat_map(|word| word.to_le_bytes()).collect();
        bytes.chunks(RUN_SIZE).map(<[u8]>::to_vec).collect()
    }

    fn len_of(run: &[u8]) -> usize {
        usize::from_le_bytes(run[RUN_LEN..RUN_LEN + 8].try_into().unwrap())
    }

    fn colour(rgba: u32) -> Style {
        Style { color: Some(Color::Rgba(rgba)), ..Style::default() }
    }

    #[test]
    fn a_line_s_spans_are_anchored_at_its_end() {
        let style = Style {
            color: Some(Color::Rgba(0xff88_00ff)),
            background: Some(Color::Token("background-mod-subtle".into())),
            bold: true,
            ..Style::default()
        };
        let text = "see ■ #ff8800 and ■ #00f here";
        let second = text.rfind('■').unwrap();
        let marked = mark(text, &[(4, 7, style.clone()), (second, second + 3, colour(0x0000_ffff))]);
        // One variation selector, at the end of the line.
        assert_eq!(marked.len(), text.len() + 4);
        assert!(marked.starts_with(text));
        assert_eq!(drawn(&marked), (text.to_owned(), vec![("■".to_owned(), style), ("■".to_owned(), colour(0x0000_ffff))]));
    }

    #[test]
    fn each_line_has_its_own_anchor() {
        let text = "a ■ x\nb ■ c.\n■ y";
        let spans: Vec<_> = text.match_indices('■').map(|(at, _)| (at, at + 3, colour(0x1111_11ff))).collect();
        let marked = mark(text, &spans);
        assert_eq!(marked.len(), text.len() + 12);
        assert_eq!(marked.lines().count(), 3);
        let (plain, styled) = drawn(&marked);
        assert_eq!(plain, text);
        assert_eq!(styled.len(), 3);
    }

    #[test]
    fn a_link_is_styled_by_its_text_and_left_whole() {
        let style = Style { underline: true, ..Style::default() };
        let text = "look: https://example.com/spans-test and ■ x";
        let start = text.find("https").unwrap();
        let swatch = text.find('■').unwrap();
        let marked = mark(text, &[(start, start + 30, style.clone()), (swatch, swatch + 3, colour(0x4444_44ff))]);
        // The link is left as it is; the square's anchor is at the end.
        assert!(marked.starts_with(text) && marked.len() == text.len() + 4);
        assert_eq!(drawn(&marked).1, vec![("■".to_owned(), colour(0x4444_44ff))]);
        // Phoenix draws the link as a text of its own, styled whole.
        let link = &text[start..start + 30];
        assert_eq!(find_spans(link), vec![Found { start: 0, end: 30, style: Some(style) }]);
        assert!(find_spans("https://example.com/other").is_empty());
    }

    #[test]
    fn anchors_go_after_words_and_not_after_marks_emoji_or_code() {
        assert!(!anchor_fits("a b", 2));
        assert!(!anchor_fits("ab", 1));
        assert!(!anchor_fits("e\u{301}", 1));
        assert!(!anchor_fits("🙂", 4));
        assert!(!anchor_fits("■", 3));
        assert!(!anchor_fits("`x`", 3));
        assert!(!anchor_fits("go www.example.com", 18));
        assert!(anchor_fits("ab x", 2) && anchor_fits("end.", 4) && anchor_fits("<@123>", 6));
    }

    #[test]
    fn unknown_anchors_and_lost_text_draw_nothing() {
        assert!(find_spans("plain").is_empty());
        // An anchor whose spans' text is no longer before it.
        let marked = mark("ab", &[(0, 2, colour(0x3333_33ff))]);
        let changed = marked.replace("ab", "xy");
        assert!(find_spans(&changed).iter().all(|span| span.style.is_none()));
    }

    #[test]
    fn the_oldest_anchor_is_given_out_again_when_all_are_used() {
        let mut table = Table { entries: Vec::new(), clock: 0 };
        let spans = |text: &str| vec![(text.to_owned(), Style::default())];
        for number in 0..ANCHORS {
            assert_eq!(table.number(spans(&number.to_string())), number);
        }
        assert_eq!(table.number(spans("0")), 0);
        assert_eq!(table.number(spans("new")), 1);
        assert_eq!(anchor_number(anchor(17)), Some(17));
    }

    #[test]
    fn runs_are_split_at_span_edges_and_styled() {
        // Two runs of 5 and 10 bytes; a span over bytes 3..8.
        let mut runs = run(5, 0.25);
        runs.extend(run(10, 0.5));
        let spans = vec![Found {
            start: 3,
            end: 8,
            style: Some(Style { color: Some(Color::Rgba(0xff00_00ff)), background: Some(Color::Rgba(0x0000_0080)), underline: true, ..Style::default() }),
        }];
        let out = runs_of(&restyled(&runs, &spans).unwrap());
        assert_eq!(out.iter().map(|run| len_of(run)).collect::<Vec<_>>(), vec![3, 2, 3, 7]);
        // The pieces inside the span are red, with a background and underline.
        for piece in &out[1..3] {
            assert_eq!(&piece[RUN_COLOR..RUN_COLOR + 16], &hsla_bytes(0xff00_00ff));
            assert_eq!(piece[RUN_BACKGROUND], 1);
            assert_eq!(&piece[RUN_BACKGROUND_COLOR..RUN_BACKGROUND_COLOR + 16], &hsla_bytes(0x0000_0080));
            assert_eq!(u32::from_le_bytes(piece[RUN_UNDERLINE..RUN_UNDERLINE + 4].try_into().unwrap()), 0);
        }
        // The pieces outside keep their own colour and nothing else.
        assert_eq!(f32::from_le_bytes(out[0][..4].try_into().unwrap()), 0.25);
        assert_eq!(f32::from_le_bytes(out[3][..4].try_into().unwrap()), 0.5);
        assert_eq!(out[3][RUN_BACKGROUND], 0);
        assert_eq!(u32::from_le_bytes(out[3][RUN_UNDERLINE..RUN_UNDERLINE + 4].try_into().unwrap()), 2);
    }

    #[test]
    fn runs_without_spans_are_left() {
        let runs = run(12, 0.5);
        assert_eq!(restyled(&runs, &[]), None);
        // A span past the runs' end touches nothing.
        assert_eq!(restyled(&runs, &[Found { start: 20, end: 30, style: Some(Style::default()) }]), None);
    }

    #[test]
    fn bold_and_italic_change_the_runs_font() {
        let mut runs = run(4, 0.5);
        put(&mut runs, RUN_WEIGHT, &400f32.to_le_bytes());
        let style = Style { bold: true, italic: true, strikethrough: true, ..Style::default() };
        let out = runs_of(&restyled(&runs, &[Found { start: 0, end: 4, style: Some(style) }]).unwrap());
        assert_eq!(f32::from_le_bytes(out[0][RUN_WEIGHT..RUN_WEIGHT + 4].try_into().unwrap()), 700.0);
        assert_eq!(out[0][RUN_STYLE], 1);
        assert_eq!(u32::from_le_bytes(out[0][RUN_STRIKE..RUN_STRIKE + 4].try_into().unwrap()), 0);
    }

    #[test]
    fn shared_strings_are_read_in_each_form() {
        let mut inline = [0u8; 24];
        inline[0] = 3;
        inline[1..4].copy_from_slice(b"abc");
        assert_eq!(unsafe { shared_str(inline.as_ptr()) }, Some(&b"abc"[..]));
        let text: &'static str = "static text";
        let mut borrowed = [0u8; 24];
        borrowed[0] = 0x18;
        borrowed[8..16].copy_from_slice(&(text.as_ptr() as usize).to_le_bytes());
        borrowed[16..24].copy_from_slice(&text.len().to_le_bytes());
        assert_eq!(unsafe { shared_str(borrowed.as_ptr()) }, Some(text.as_bytes()));
        let mut arc = vec![0u8; 16];
        arc.extend_from_slice(b"shared");
        let mut owned = [0u8; 24];
        owned[0] = 0x19;
        owned[8..16].copy_from_slice(&(arc.as_ptr() as usize).to_le_bytes());
        owned[16..24].copy_from_slice(&6usize.to_le_bytes());
        assert_eq!(unsafe { shared_str(owned.as_ptr()) }, Some(&b"shared"[..]));
        owned[0] = 0x1a;
        assert_eq!(unsafe { shared_str(owned.as_ptr()) }, None);
    }

    #[test]
    fn colours_are_css_or_theme_tokens() {
        assert_eq!(Color::parse("#ff8800"), Some(Color::Rgba(0xff88_00ff)));
        assert_eq!(Color::parse("rgb(255, 0, 0)"), Some(Color::Rgba(0xff00_00ff)));
        assert_eq!(Color::parse("text-link"), Some(Color::Token("text-link".into())));
        assert_eq!(Color::parse("Not A Token"), None);
        assert_eq!(Color::parse(""), None);
    }
}
