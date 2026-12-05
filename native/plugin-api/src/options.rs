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
//! A text option is changed with a button that asks for a new line in a
//! window of the host's, which needs the `desktop` capability and the
//! `desktop: dialogs` permission.

use super::*;
use std::sync::{Mutex, PoisonError};

const NAMESPACE: &str = "options";
/// What the button that changes a text option is called, after its ID.
const CHANGE_SUFFIX: &str = ".change";
/// The longest text option kept.
const MAX_TEXT: usize = 4000;

/// One option on the page.
#[derive(Clone, Copy)]
pub enum Opt {
    Switch { id: &'static str, title: &'static str, subtitle: &'static str, default: bool },
    Text { id: &'static str, title: &'static str, subtitle: &'static str, default: &'static str },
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

    pub const fn section(title: &'static str, subtitle: &'static str) -> Self {
        Self::Section { title, subtitle }
    }

    fn id(&self) -> Option<&'static str> {
        match *self {
            Self::Switch { id, .. } | Self::Text { id, .. } => Some(id),
            Self::Section { .. } => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Value {
    Switch(bool),
    Text(String),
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
}

/// An owned settings row, kept to publish the page again.
#[derive(Clone)]
pub enum Row {
    Text { title: String, subtitle: String },
    Section { title: String, subtitle: String },
    Button { id: String, title: String, subtitle: String, label: String },
    Switch { id: String, title: String, subtitle: String, checked: bool },
}

impl Row {
    fn item(&self) -> SettingsItem<'_> {
        match self {
            Self::Text { title, subtitle } => SettingsItem::Text { title, subtitle },
            Self::Section { title, subtitle } => SettingsItem::Section { title, subtitle },
            Self::Button { id, title, subtitle, label } => SettingsItem::Button { id, title, subtitle, label },
            Self::Switch { id, title, subtitle, checked } => SettingsItem::Switch { id, title, subtitle, checked: *checked },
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
                Opt::Text { default, .. } => Value::Text(
                    saved.and_then(|bytes| String::from_utf8(bytes).ok()).unwrap_or_else(|| default.to_owned()),
                ),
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

    /// A text option's value; empty for an ID that is not one.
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

    /// The settings interface, for the plugin's handler and composer button.
    pub fn settings(&self) -> Settings {
        self.settings
    }

    /// Publishes the rows again as they are now.
    pub fn republish(&self) -> Result<(), Status> {
        let extra = self.extra.lock().unwrap_or_else(PoisonError::into_inner).clone();
        let values = self.values.lock().unwrap_or_else(PoisonError::into_inner).clone();
        let notice = self.notice.lock().unwrap_or_else(PoisonError::into_inner).clone();
        let shown: Vec<String> = values
            .iter()
            .zip(self.options)
            .map(|(value, option)| match (value, option) {
                (Value::Text(text), Opt::Text { subtitle, .. }) => shown_text(text, subtitle),
                _ => String::new(),
            })
            .collect();
        let ids: Vec<String> = self.options.iter().map(|option| format!("{}{CHANGE_SUFFIX}", option.id().unwrap_or(""))).collect();
        let mut items = Vec::with_capacity(self.options.len() + extra.len() + 1);
        for (index, option) in self.options.iter().enumerate() {
            items.push(match *option {
                Opt::Section { title, subtitle } => SettingsItem::Section { title, subtitle },
                Opt::Switch { id, title, subtitle, .. } => {
                    SettingsItem::Switch { id, title, subtitle, checked: values[index] == Value::Switch(true) }
                }
                Opt::Text { title, .. } => {
                    SettingsItem::Button { id: &ids[index], title, subtitle: &shown[index], label: "Change" }
                }
            });
        }
        items.extend(extra.iter().map(Row::item));
        if !notice.is_empty() {
            items.push(SettingsItem::Text { title: "Could not do that", subtitle: &notice });
        }
        self.settings.set_items(&items)
    }

    /// Handles a settings event if it is one of the options': saves the new
    /// value and publishes the page again. Returns whether a value changed.
    /// Call it from the settings handler, which may block.
    pub fn handle(&self, id: &str, value: u8) -> Result<bool, Status> {
        if let Some(at) = self.index(id)
            && matches!(self.options[at], Opt::Switch { .. })
        {
            return self.set(at, Value::Switch(value != 0));
        }
        let Some(at) = id.strip_suffix(CHANGE_SUFFIX).and_then(|id| self.index(id)) else { return Ok(false) };
        let Opt::Text { title, .. } = self.options[at] else { return Ok(false) };
        let asked = self.host.desktop().and_then(|desktop| desktop.ask(title, "Save", None));
        match asked {
            Ok(Some(text)) => {
                let text: String = text.trim().chars().take(MAX_TEXT).collect();
                self.set(at, Value::Text(text))
            }
            Ok(None) => Ok(false),
            Err(status) => {
                self.set_notice("This plugin cannot ask for text: allow it to show windows.");
                Err(status)
            }
        }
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
            Some(at) if matches!(self.options[at], Opt::Text { .. }) => {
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

/// A text option's row subtitle: what it does, then its value.
fn shown_text(text: &str, subtitle: &str) -> String {
    let value = if text.is_empty() {
        "Not set".to_owned()
    } else {
        let short: String = text.chars().take(80).collect();
        if short.len() < text.len() { format!("“{short}…”") } else { format!("“{short}”") }
    };
    if subtitle.is_empty() { value } else { format!("{subtitle} · {value}") }
}
