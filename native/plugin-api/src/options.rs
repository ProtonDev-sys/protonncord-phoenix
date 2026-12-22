//! A plugin's options: switches and lines of text, kept in its storage and
//! shown on its settings page. Most plugins need only this much settings
//! code:
//!
//! ```ignore
//! const OPTIONS: &[Opt] = &[Opt::switch("on", "Hide typing", "Nobody sees you typing", true)];
//! let options = Options::load(host, OPTIONS)?;
//! options.publish("SilentTyping", "Hides that you are typing.")?;
//! // In the settings handler:
//! if options.handle(id, value)? { /* apply the new values */ }
//! ```
//!
//! A text option is a text field on the page: the user types in it, and
//! the handler is told when they leave it having changed it. A choice is
//! one of a few names, picked from buttons or a dropdown and read as text.
//!
//! Most rows need no line under their title. What a field takes is shown in
//! it while it is empty ([`Opt::field`]), and a number is held to its range
//! as it is typed ([`Opt::number`]); a subtitle is for what the row cannot
//! show, such as what happens later or elsewhere.

use super::*;
use std::sync::{Mutex, PoisonError};

const NAMESPACE: &str = "options";
/// The longest text option kept.
const MAX_TEXT: usize = 4000;

/// One option on the page.
#[derive(Clone, Copy)]
pub enum Opt {
    Switch { id: &'static str, title: &'static str, subtitle: &'static str, default: bool },
    Text { id: &'static str, title: &'static str, subtitle: &'static str, default: &'static str },
    /// One of `options` by name, kept and read as text: [`Options::text`]
    /// gives the name chosen.
    Choice {
        id: &'static str,
        title: &'static str,
        subtitle: &'static str,
        options: &'static [&'static str],
        default: &'static str,
    },
    /// Text whose field says `hint` while it is empty.
    Field { id: &'static str, title: &'static str, subtitle: &'static str, hint: &'static str, default: &'static str },
    /// A number from `low` to `high`, kept and read as text: whole where
    /// both of those are.
    Number { id: &'static str, title: &'static str, low: f64, high: f64, default: &'static str },
    /// A heading for the options after it.
    Section { title: &'static str, subtitle: &'static str },
}

impl Opt {
    pub const fn switch(id: &'static str, title: &'static str, subtitle: &'static str, default: bool) -> Self {
        Self::Switch { id, title, subtitle, default }
    }

    pub const fn text(id: &'static str, title: &'static str, subtitle: &'static str, default: &'static str) -> Self {
        Self::Text { id, title, subtitle, default }
    }

    /// Text whose field shows, while it is empty, what goes in it.
    pub const fn field(id: &'static str, title: &'static str, hint: &'static str, default: &'static str) -> Self {
        Self::Field { id, title, subtitle: "", hint, default }
    }

    /// A number from `low` to `high`. One typed past either becomes it, what
    /// is no number leaves the one before, and nothing at all is `default`
    /// again: the field shows which.
    pub const fn number(id: &'static str, title: &'static str, low: f64, high: f64, default: &'static str) -> Self {
        Self::Number { id, title, low, high, default }
    }

    /// One of `options`, 2 to [`MAX_CHOICES`] names, `default` being one
    /// of them.
    pub const fn choice(
        id: &'static str,
        title: &'static str,
        subtitle: &'static str,
        options: &'static [&'static str],
        default: &'static str,
    ) -> Self {
        Self::Choice { id, title, subtitle, options, default }
    }

    pub const fn section(title: &'static str, subtitle: &'static str) -> Self {
        Self::Section { title, subtitle }
    }

    fn id(&self) -> Option<&'static str> {
        match *self {
            Self::Switch { id, .. }
            | Self::Text { id, .. }
            | Self::Field { id, .. }
            | Self::Number { id, .. }
            | Self::Choice { id, .. } => Some(id),
            Self::Section { .. } => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Value {
    Switch(bool),
    Text(String),
}

impl Value {
    fn text(&self) -> &str {
        match self {
            Self::Text(text) => text,
            Self::Switch(_) => "",
        }
    }
}

/// The one of `options` that `text` names: whatever its capitals, or its
/// first letters, as a value typed before the option was a choice may
/// be; `default` for anything else.
fn named(options: &[&'static str], text: &str, default: &'static str) -> &'static str {
    let text = text.trim();
    let starts = |option: &&&str| {
        !text.is_empty() && option.get(..text.len()).is_some_and(|start| start.eq_ignore_ascii_case(text))
    };
    options
        .iter()
        .find(|option| option.eq_ignore_ascii_case(text))
        .or_else(|| options.iter().find(starts))
        .copied()
        .unwrap_or(default)
}

/// The number `typed` is, held from `low` to `high`, as it is kept. `None`
/// for what is no number.
fn held(typed: &str, low: f64, high: f64) -> Option<String> {
    let typed = typed.trim().trim_end_matches('%').trim_end();
    let whole = low.fract() == 0.0 && high.fract() == 0.0;
    // Where numbers are whole, the comma of "1,440" parts its thousands.
    let thousands = |typed: &str| {
        let mut parts = typed.split(',');
        parts.next().is_some_and(|first| (1..=3).contains(&first.len())) && parts.all(|part| part.len() == 3)
    };
    let typed = if whole && thousands(typed) { typed.replace(',', "") } else { typed.replace(',', ".") };
    let number: f64 = typed.parse().ok()?;
    if number.is_nan() {
        return None;
    }
    let held = number.clamp(low, high);
    Some(if whole { held.round() } else { held }.to_string())
}

/// A plugin's options and their values.
pub struct Options {
    host: Host,
    settings: Settings,
    options: &'static [Opt],
    values: Mutex<Vec<Value>>,
    /// Shown last on the page while set: what went wrong, for the user.
    notice: Mutex<String>,
    /// The plugin's own rows after the options, as last published.
    extra: Mutex<Vec<Row>>,
    /// The plugin's own rows before the options.
    lead: Mutex<Vec<Row>>,
}

/// An owned settings row, kept to publish the page again.
#[derive(Clone)]
pub enum Row {
    Text { title: String, subtitle: String },
    Section { title: String, subtitle: String },
    Button { id: String, title: String, subtitle: String, label: String },
    Switch { id: String, title: String, subtitle: String, checked: bool },
    /// A text field the plugin answers itself, through its handler and
    /// `input_text`. A secret one never shows what it holds.
    Input { id: String, title: String, subtitle: String, value: String, secret: bool },
    /// A dropdown the plugin answers itself: its handler is given the
    /// number of the option picked. 2 to [`MAX_CHOICES`] options of up to
    /// 60 characters, or the host refuses the page.
    Choice { id: String, title: String, subtitle: String, options: Vec<String>, chosen: usize },
    /// A text field that says `hint` while it is empty; with `search`,
    /// Discord's search bar, whose text is sent as it is typed.
    Field { id: String, title: String, subtitle: String, value: String, hint: String, search: bool },
    /// A line of text or a switch with a few words in a tag at its end.
    Tagged(String, Box<Row>),
    /// A row that folds away under the row above it, whose title opens
    /// and closes it.
    Under(Box<Row>),
}

impl Row {
    /// The row with `tag` at its end, or as it is for none.
    pub fn tagged(self, tag: &str) -> Self {
        if tag.is_empty() { self } else { Self::Tagged(tag.to_owned(), Box::new(self)) }
    }

    /// The row folded away under the one above it.
    pub fn under(self) -> Self {
        Self::Under(Box::new(self))
    }

    /// The names a choice's dropdown lists, borrowed while its item is
    /// published.
    fn names(&self) -> Vec<&str> {
        match self {
            Self::Choice { options, .. } => options.iter().take(MAX_CHOICES).map(String::as_str).collect(),
            Self::Tagged(_, row) | Self::Under(row) => row.names(),
            _ => Vec::new(),
        }
    }

    fn row<'a>(&'a self, names: &'a [&'a str]) -> SettingsRow<'a> {
        match self {
            Self::Tagged(tag, row) => SettingsRow { tag, ..row.row(names) },
            Self::Under(row) => SettingsRow { under: true, ..row.row(names) },
            row => SettingsRow { item: row.item(names), tag: "", under: false },
        }
    }

    fn item<'a>(&'a self, names: &'a [&'a str]) -> SettingsItem<'a> {
        match self {
            Self::Choice { id, title, subtitle, chosen, .. } => {
                SettingsItem::Choice { id, title, subtitle, options: names, chosen: (*chosen).min(names.len().saturating_sub(1)) }
            }
            Self::Text { title, subtitle } => SettingsItem::Text { title, subtitle },
            Self::Section { title, subtitle } => SettingsItem::Section { title, subtitle },
            Self::Button { id, title, subtitle, label } => SettingsItem::Button { id, title, subtitle, label },
            Self::Switch { id, title, subtitle, checked } => SettingsItem::Switch { id, title, subtitle, checked: *checked },
            Self::Input { id, title, subtitle, value, secret } => {
                SettingsItem::Input { id, title, subtitle, value, secret: *secret }
            }
            Self::Field { id, title, subtitle, value, hint, search } => {
                SettingsItem::Field { id, title, subtitle, value, hint, search: *search }
            }
            Self::Tagged(_, row) | Self::Under(row) => row.item(names),
        }
    }
}

impl Options {
    /// The options' saved values, or their defaults.
    pub fn load(host: Host, options: &'static [Opt]) -> Result<Self, Status> {
        let read = host.storage()?.begin_read(NAMESPACE)?;
        let mut values = Vec::with_capacity(options.len());
        for option in options {
            let saved = match option.id() {
                Some(id) => read.get(id.as_bytes())?,
                None => None,
            };
            values.push(match *option {
                Opt::Switch { default, .. } => Value::Switch(saved.map_or(default, |bytes| bytes.first() == Some(&1))),
                Opt::Text { default, .. } | Opt::Field { default, .. } => Value::Text(
                    saved.and_then(|bytes| String::from_utf8(bytes).ok()).unwrap_or_else(|| default.to_owned()),
                ),
                // One saved before the option was a number may be anything.
                Opt::Number { low, high, default, .. } => Value::Text(
                    saved
                        .and_then(|bytes| held(std::str::from_utf8(&bytes).ok()?, low, high))
                        .unwrap_or_else(|| default.to_owned()),
                ),
                Opt::Choice { options, default, .. } => {
                    let saved = saved.and_then(|bytes| String::from_utf8(bytes).ok());
                    Value::Text(named(options, saved.as_deref().unwrap_or(default), default).to_owned())
                }
                Opt::Section { .. } => Value::Switch(false),
            });
        }
        Ok(Self {
            host,
            settings: host.settings()?,
            options,
            values: Mutex::new(values),
            notice: Mutex::new(String::new()),
            extra: Mutex::new(Vec::new()),
            lead: Mutex::new(Vec::new()),
        })
    }

    fn index(&self, id: &str) -> Option<usize> {
        self.options.iter().position(|option| option.id() == Some(id))
    }

    /// A switch's value; false for an ID that is not a switch.
    pub fn on(&self, id: &str) -> bool {
        let values = self.values.lock().unwrap_or_else(PoisonError::into_inner);
        self.index(id).is_some_and(|at| values[at] == Value::Switch(true))
    }

    /// A text option's value, or the name chosen of a choice; empty for an
    /// ID that is neither.
    pub fn text(&self, id: &str) -> String {
        let values = self.values.lock().unwrap_or_else(PoisonError::into_inner);
        match self.index(id).map(|at| &values[at]) {
            Some(Value::Text(text)) => text.clone(),
            _ => String::new(),
        }
    }

    /// Publishes the page with every option as it is now, then the
    /// plugin's own rows.
    pub fn publish(&self, title: &str, description: &str) -> Result<(), Status> {
        self.settings.publish_page(title, description)?;
        self.republish()
    }

    /// Sets the plugin's own rows after the options, and publishes them.
    pub fn set_extra(&self, rows: Vec<Row>) -> Result<(), Status> {
        *self.extra.lock().unwrap_or_else(PoisonError::into_inner) = rows;
        self.republish()
    }

    /// Sets the plugin's own rows before the options, and the ones after
    /// them, and publishes both at once.
    pub fn set_rows(&self, lead: Vec<Row>, extra: Vec<Row>) -> Result<(), Status> {
        *self.lead.lock().unwrap_or_else(PoisonError::into_inner) = lead;
        self.set_extra(extra)
    }

    /// The settings interface, for the plugin's handler and composer button.
    pub fn settings(&self) -> Settings {
        self.settings
    }

    /// Publishes the rows again as they are now.
    pub fn republish(&self) -> Result<(), Status> {
        let lead = self.lead.lock().unwrap_or_else(PoisonError::into_inner).clone();
        let extra = self.extra.lock().unwrap_or_else(PoisonError::into_inner).clone();
        let values = self.values.lock().unwrap_or_else(PoisonError::into_inner).clone();
        let notice = self.notice.lock().unwrap_or_else(PoisonError::into_inner).clone();
        let lead_names: Vec<Vec<&str>> = lead.iter().map(Row::names).collect();
        let extra_names: Vec<Vec<&str>> = extra.iter().map(Row::names).collect();
        let mut items = Vec::with_capacity(lead.len() + self.options.len() + extra.len() + 1);
        let plain = |item| SettingsRow { item, tag: "", under: false };
        items.extend(lead.iter().zip(&lead_names).map(|(row, names)| row.row(names)));
        for (index, option) in self.options.iter().enumerate() {
            items.push(plain(match *option {
                Opt::Section { title, subtitle } => SettingsItem::Section { title, subtitle },
                Opt::Switch { id, title, subtitle, .. } => {
                    SettingsItem::Switch { id, title, subtitle, checked: values[index] == Value::Switch(true) }
                }
                Opt::Text { id, title, subtitle, .. } => {
                    SettingsItem::Input { id, title, subtitle, value: values[index].text(), secret: false }
                }
                Opt::Field { id, title, subtitle, hint, .. } => {
                    SettingsItem::Field { id, title, subtitle, value: values[index].text(), hint, search: false }
                }
                Opt::Number { id, title, default, .. } => {
                    SettingsItem::Field { id, title, subtitle: "", value: values[index].text(), hint: default, search: false }
                }
                Opt::Choice { id, title, subtitle, options, .. } => {
                    let chosen = match &values[index] {
                        Value::Text(text) => options.iter().position(|option| *option == text.as_str()),
                        Value::Switch(_) => None,
                    };
                    SettingsItem::Choice { id, title, subtitle, options, chosen: chosen.unwrap_or(0) }
                }
            }));
        }
        items.extend(extra.iter().zip(&extra_names).map(|(row, names)| row.row(names)));
        if !notice.is_empty() {
            items.push(plain(SettingsItem::Text { title: "Could not do that", subtitle: &notice }));
        }
        self.settings.set_rows(&items)
    }

    /// Handles a settings event if it is one of the options': saves the new
    /// value and publishes the page again. Returns whether a value changed.
    /// Call it from the settings handler, which may block.
    pub fn handle(&self, id: &str, value: u8) -> Result<bool, Status> {
        let Some(at) = self.index(id) else { return Ok(false) };
        match self.options[at] {
            Opt::Switch { .. } => self.set(at, Value::Switch(value != 0)),
            // The field was left with other text in it: what was typed is
            // read from the page.
            Opt::Text { .. } | Opt::Field { .. } => {
                let typed = self.typed(id)?;
                self.set(at, Value::Text(typed.trim().chars().take(MAX_TEXT).collect()))
            }
            Opt::Number { low, high, default, .. } => {
                let typed = self.typed(id)?;
                // Emptied, it is what it was at first.
                let typed = if typed.trim().is_empty() { default } else { &typed };
                let changed = match held(typed, low, high) {
                    Some(number) => self.set(at, Value::Text(number))?,
                    None => false,
                };
                if !changed {
                    // The field goes back to the number there is.
                    self.republish()?;
                }
                Ok(changed)
            }
            // The number of the option picked.
            Opt::Choice { options, .. } => match options.get(usize::from(value)) {
                Some(option) => self.set(at, Value::Text((*option).to_owned())),
                None => Ok(false),
            },
            Opt::Section { .. } => Ok(false),
        }
    }

    /// What was typed in the field of the option `id`.
    fn typed(&self, id: &str) -> Result<String, Status> {
        self.settings.input_text(id, 0).inspect_err(|_| self.set_notice("What you typed could not be read."))
    }

    /// Changes a switch from the plugin's own code, such as its composer
    /// button, and saves it.
    pub fn set_switch(&self, id: &str, on: bool) -> Result<bool, Status> {
        match self.index(id) {
            Some(at) if matches!(self.options[at], Opt::Switch { .. }) => self.set(at, Value::Switch(on)),
            _ => Err(INVALID_ARGUMENT),
        }
    }

    /// Changes a text option from the plugin's own code, such as a preset
    /// button, and saves it.
    pub fn set_text(&self, id: &str, text: &str) -> Result<bool, Status> {
        match self.index(id) {
            Some(at) if matches!(self.options[at], Opt::Text { .. } | Opt::Field { .. } | Opt::Number { .. }) => {
                self.set(at, Value::Text(text.trim().chars().take(MAX_TEXT).collect()))
            }
            _ => Err(INVALID_ARGUMENT),
        }
    }

    /// Shows `notice` at the foot of the page until it is cleared with "".
    pub fn set_notice(&self, notice: &str) {
        *self.notice.lock().unwrap_or_else(PoisonError::into_inner) = notice.to_owned();
        let _ = self.republish();
    }

    fn set(&self, at: usize, value: Value) -> Result<bool, Status> {
        let mut values = self.values.lock().unwrap_or_else(PoisonError::into_inner);
        if values[at] == value {
            return Ok(false);
        }
        let id = self.options[at].id().ok_or(INVALID_ARGUMENT)?;
        let bytes = match &value {
            Value::Switch(on) => vec![u8::from(*on)],
            Value::Text(text) => text.as_bytes().to_vec(),
        };
        let mut write = self.host.storage()?.begin_write(NAMESPACE)?;
        write.put(id.as_bytes(), &bytes)?;
        write.commit()?;
        values[at] = value;
        drop(values);
        self.notice.lock().unwrap_or_else(PoisonError::into_inner).clear();
        self.republish()?;
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::held;

    #[test]
    fn a_number_is_held_to_its_range() {
        let volume = |typed| held(typed, 0.0, 100.0);
        assert_eq!(volume("50").as_deref(), Some("50"));
        assert_eq!(volume(" 250% ").as_deref(), Some("100"));
        assert_eq!(volume("-3").as_deref(), Some("0"));
        assert_eq!(volume("33.6").as_deref(), Some("34"));
        assert_eq!(volume("loud"), None);
        assert_eq!(volume("nan"), None);
        assert_eq!(volume("33,6").as_deref(), Some("34"));
        assert_eq!(held("1,440", 10.0, 2000.0).as_deref(), Some("1440"));
        assert_eq!(held("1,440", 10.0, 1000.5).as_deref(), Some("10"));
        // A range with a fraction in it keeps fractions, typed either way.
        let speed = |typed| held(typed, 0.5, 1.5);
        assert_eq!(speed("1,25").as_deref(), Some("1.25"));
        assert_eq!(speed("0").as_deref(), Some("0.5"));
        assert_eq!(speed("1").as_deref(), Some("1"));
    }
}
