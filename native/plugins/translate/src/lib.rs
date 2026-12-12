#![cfg(windows)]

mod languages;
mod provider;

use protoncord_phoenix_api::{
    COMPOSER_ACTIVE, COMPOSER_EVENT_ID, COMPOSER_NEUTRAL, ERROR, Host, INVALID_ARGUMENT, LogLevel,
    Net, OK, Outgoing, PLUGIN_PANICKED, PcOp, PcStr, Plugin, Settings, SettingsItem, Status,
    TaskHandle, TimerAction, Translation, export_plugin,
};
use provider::{Config, Provider};
use std::{
    collections::VecDeque,
    ffi::c_void,
    fs::{self, OpenOptions},
    io::{self, Read, Write},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, PoisonError,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant, SystemTime},
};
use zeroize::Zeroizing;

const NAMESPACE: &str = "credentials";
/// The settings file, by its name in the plugin's data folder.
const CONFIG: &str = "settings.json";
const CONFIG_LIMIT: u64 = 8192;
/// Said where Translate was not allowed to change what the user sends.
const CANNOT_SEND: &str = "Allow Outgoing messages for Translate first";
/// The longest a message waits to be translated on its way out: it is
/// sent as typed after that.
const SEND_TIMEOUT: Duration = Duration::from_secs(8);
/// How many translations of sent text are remembered, and for how long.
/// The host asks for a message's translation ahead of the send, and then
/// again as the message leaves: the second answer is the first, remembered.
const SENT_KEPT: usize = 8;
const SENT_FOR: Duration = Duration::from_secs(120);

/// A translation of text the user sent.
struct Sent {
    /// The settings it was made with, as the settings file has them.
    settings: String,
    text: String,
    translated: String,
    at: Instant,
}

fn rewrite_content(body: &str, f: impl FnOnce(&str) -> Option<String>) -> Option<String> {
    let mut value: serde_json::Value = serde_json::from_str(body).ok()?;
    let object = value.as_object_mut()?;
    let content = object.get("content")?.as_str()?;
    let translated = f(content)?;
    if translated == content {
        return None;
    }
    object.insert("content".to_owned(), serde_json::Value::String(translated));
    serde_json::to_string(&value).ok()
}

fn should_auto_translate(text: &str) -> bool {
    let trimmed = text.trim();
    !trimmed.is_empty()
        && !trimmed.starts_with('/')
        && !trimmed.starts_with("PCEM")
        && !trimmed.starts_with("PCEK")
}

struct State {
    host: Host,
    settings: Settings,
    translation: Translation,
    net: Net,
    config: PathBuf,
    status: Mutex<String>,
    /// What the page last showed, so unchanged refreshes are skipped.
    shown: Mutex<String>,
    /// The settings file's size and time when the timer last looked.
    seen: Mutex<Option<Stamp>>,
    /// The channel whose composer menu was last opened, if any.
    open_channel: Mutex<u64>,
    /// Whether the outgoing send hook was registered.
    can_send: AtomicBool,
    /// The last translations of sent text, newest last.
    sent: Mutex<VecDeque<Sent>>,
}

struct Translate(Arc<State>, Option<TaskHandle>);

impl Plugin for Translate {
    fn new(host: Host) -> Result<Self, Status> {
        Ok(Self(Arc::new(State {
            host,
            settings: host.settings()?,
            translation: host.translation()?,
            net: host.net()?,
            config: host.data_dir()?.join(CONFIG),
            status: Mutex::new(String::new()),
            shown: Mutex::new(String::new()),
            seen: Mutex::new(None),
            open_channel: Mutex::new(0),
            can_send: AtomicBool::new(false),
            sent: Mutex::new(VecDeque::new()),
        }), None))
    }

    fn start(&mut self) -> Result<(), Status> {
        if ensure_config(&self.0.config).is_err() {
            return Err(ERROR);
        }
        self.0.migrate();
        self.0.settings.publish_page(
            "Translate",
            "Right-click a message to translate it. The language button beside the message box translates what you send.",
        )?;
        let _ = self.0.settings.set_composer_icon("Language");
        let user = (&raw const self.0).cast_mut().cast();
        // SAFETY: the instance owns this Arc until after all UI callbacks are drained.
        unsafe {
            self.0.settings.set_handler(Some(on_settings), user)?;
            self.0.translation.set_raw_handler(Some(on_translate), user)?;
        }
        match self.0.host.send_hooks() {
            Ok(send_hooks) => {
                let state = Arc::clone(&self.0);
                if send_hooks.set(move |outgoing| state.on_send(outgoing)).is_ok() {
                    self.0.can_send.store(true, Ordering::Relaxed);
                    // A translator takes its time: the host asks ahead of
                    // the send, where Discord does not wait. An older host
                    // cannot, and waits as it did.
                    let _ = send_hooks.ask_ahead(true);
                }
            }
            Err(_) => {
                self.0
                    .host
                    .log(LogLevel::INFO, "outgoing auto-translate disabled: send hook unavailable");
            }
        }
        // A host that will not show the page (one from before the language
        // lists were dropdowns, until Phoenix is restarted with the one this
        // came with) still translates: the timer below tries again.
        if let Err(status) = self.0.refresh() {
            self.0.host.log(LogLevel::WARN, &format!("the settings page could not be shown yet ({status:?})"));
            self.0.forget_config();
        }
        // Follows edits to the settings file without a reload button.
        let state = Arc::clone(&self.0);
        self.1 = Some(self.0.host.tasks()?.every(Duration::from_secs(2), Duration::from_secs(2), move || {
            if state.config_changed() && state.refresh().is_err() {
                state.forget_config();
            }
            TimerAction::Continue
        })?);
        Ok(())
    }

    fn stop(&mut self) -> Result<(), Status> {
        self.1 = None;
        Ok(())
    }
}

fn ensure_config(path: &Path) -> io::Result<()> {
    match OpenOptions::new().create_new(true).write(true).open(path) {
        Ok(mut file) => file.write_all(&serde_json::to_vec_pretty(&Config::default())?),
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => Ok(()),
        Err(error) => Err(error),
    }
}

/// A file's size and time, or `None` while there is no such file.
type Stamp = Option<(u64, Option<SystemTime>)>;

/// Whether the file at `path` is another than when `seen` was last asked
/// about, which the first asking always is.
fn file_changed(path: &Path, seen: &Mutex<Option<Stamp>>) -> bool {
    let stamp = fs::metadata(path)
        .ok()
        .map(|meta| (meta.len(), meta.modified().ok()));
    let mut seen = seen.lock().unwrap_or_else(PoisonError::into_inner);
    seen.replace(stamp) != Some(stamp)
}

impl State {
    /// Whether the settings file is another than when this was last asked,
    /// by its size and time, so the timer reads it only after an edit.
    fn config_changed(&self) -> bool {
        file_changed(&self.config, &self.seen)
    }

    /// Makes the timer read the settings file again whatever its time.
    fn forget_config(&self) {
        *self.seen.lock().unwrap_or_else(PoisonError::into_inner) = None;
    }

    fn load(&self) -> Result<Config, &'static str> {
        let mut bytes = Vec::new();
        fs::File::open(&self.config)
            .and_then(|file| file.take(CONFIG_LIMIT + 1).read_to_end(&mut bytes))
            .map_err(|_| "Could not read Translate settings.")?;
        if bytes.len() > CONFIG_LIMIT as usize {
            return Err("Translate settings are too large.");
        }
        let config: Config =
            serde_json::from_slice(bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&bytes))
                .map_err(|_| "Translate settings contain invalid JSON or an unknown option.")?;
        config.validate()?;
        Ok(config)
    }

    /// An older default chose OpenAI, which fails without a key. Without a
    /// saved or environment key, switch to the free Google translator.
    fn migrate(&self) {
        let Ok(mut config) = self.load() else { return };
        if !matches!(config.provider, Provider::OpenAi)
            || !matches!(self.saved(Provider::OpenAi), Ok(None))
            || std::env::var_os(Provider::OpenAi.environment()).is_some()
        {
            return;
        }
        config.provider = Provider::GoogleFree;
        if self.store(&config).is_ok() {
            self.host.log(LogLevel::INFO, "no OpenAI key is saved; using Google Translate");
        }
    }

    fn store(&self, config: &Config) -> Result<(), &'static str> {
        let failed = "Could not save Translate settings.";
        let bytes = serde_json::to_vec_pretty(config).map_err(|_| failed)?;
        let temporary = self.config.with_extension("json.tmp");
        fs::write(&temporary, bytes).map_err(|_| failed)?;
        fs::rename(&temporary, &self.config).map_err(|_| failed)
    }

    /// The chatbar button: lit while what the user sends is translated.
    fn refresh_composer_button(&self, config: Option<&Config>) {
        let (state, tooltip) = match config {
            Some(config) if config.auto_translate && self.can_send.load(Ordering::Relaxed) => {
                (COMPOSER_ACTIVE, format!("Translate: sending in {}", languages::name(&config.sent_target_language)))
            }
            _ => (COMPOSER_NEUTRAL, "Translate".to_owned()),
        };
        let _ = self.settings.set_composer(0, state, &tooltip);
    }

    /// The chatbar button's menu: what is changed while talking. The
    /// service and its key are on the plugin's page.
    fn publish_composer_menu(&self, channel: u64, config: &Result<Config, &'static str>) {
        if channel == 0 {
            return;
        }
        let status = self.status.lock().unwrap_or_else(PoisonError::into_inner).clone();
        let can_send = self.can_send.load(Ordering::Relaxed);
        let default = Config::default();
        let shown = config.as_ref().unwrap_or(&default);
        let sending = shown.auto_translate && can_send;
        let send = languages::Menu::new(false, &shown.sent_target_language);
        let read = languages::Menu::new(false, &shown.target_language);
        let mut items = vec![
            SettingsItem::Switch {
                id: "auto_translate",
                title: "Translate what I send",
                subtitle: if can_send { "" } else { CANNOT_SEND },
                checked: sending,
            },
            SettingsItem::Choice {
                id: "sent_target",
                title: "Send in",
                subtitle: "",
                options: &send.labels,
                chosen: send.chosen,
            },
            SettingsItem::Choice {
                id: "target",
                title: "Read in",
                subtitle: "For messages you translate",
                options: &read.labels,
                chosen: read.chosen,
            },
        ];
        let problem = config.as_ref().err().map(|error| (*error).to_owned()).unwrap_or(status);
        if !problem.is_empty() {
            items.push(SettingsItem::Text { title: "Could not do that", subtitle: &problem });
        }
        let subtitle = format!("With {}", shown.provider.label());
        let _ = self.settings.set_composer_menu(channel, "Translate", &subtitle, &items);
    }

    /// Shows the settings as they are now: on the chatbar button, in its
    /// menu where one was opened, and on the plugin's page.
    fn refresh(&self) -> Result<(), Status> {
        let config = self.load();
        self.refresh_composer_button(config.as_ref().ok());
        let open_channel = *self.open_channel.lock().unwrap_or_else(PoisonError::into_inner);
        self.publish_composer_menu(open_channel, &config);
        let status = self.status.lock().unwrap_or_else(PoisonError::into_inner).clone();
        let default = Config::default();
        let shown_config = config.as_ref().unwrap_or(&default);
        let provider = shown_config.provider;
        let credential = if config.is_ok() { self.credential_status(provider) } else { "" };
        let has_key = provider.needs_credential() && matches!(self.saved(provider), Ok(Some(_)));
        let key = format!(
            "{:?}|{credential}|{has_key}|{status}",
            config.as_ref().map(|config| (
                config.provider.id(),
                &config.source_language,
                &config.target_language,
                config.auto_translate,
                &config.sent_source_language,
                &config.sent_target_language,
                &config.openai_model,
                &config.openai_reasoning_effort
            ))
        );
        let mut shown = self.shown.lock().unwrap_or_else(PoisonError::into_inner);
        if *shown == key {
            return Ok(());
        }
        let can_send = self.can_send.load(Ordering::Relaxed);
        let services: Vec<&str> = Provider::ALL.iter().map(|provider| provider.label()).collect();
        let service = Provider::ALL.iter().position(|each| each.id() == provider.id()).unwrap_or(0);
        let key_title = format!("{} key", provider.label());
        let mut items = vec![
            SettingsItem::Section { title: "Service", subtitle: "" },
            SettingsItem::Choice {
                id: "provider",
                title: "Translate with",
                subtitle: provider.about(),
                options: &services,
                chosen: service,
            },
        ];
        if provider.needs_credential() {
            items.push(SettingsItem::Input { id: "key", title: &key_title, subtitle: credential, value: "", secret: true });
            if has_key {
                items.push(SettingsItem::Button {
                    id: "remove",
                    title: "Saved key",
                    subtitle: "Kept encrypted on this computer",
                    label: "Forget",
                });
            }
        }
        if matches!(provider, Provider::OpenAi) {
            let effort = shown_config.openai_reasoning_effort.as_deref();
            items.extend([
                SettingsItem::Input {
                    id: "model",
                    title: "Model",
                    subtitle: "",
                    value: &shown_config.openai_model,
                    secret: false,
                },
                SettingsItem::Choice {
                    id: "effort",
                    title: "Reasoning",
                    subtitle: "Less is quicker",
                    options: &EFFORT_LABELS,
                    chosen: EFFORTS.iter().position(|each| *each == effort).unwrap_or(0),
                },
            ]);
        }
        let read_from = languages::Menu::new(true, &shown_config.source_language);
        let read_to = languages::Menu::new(false, &shown_config.target_language);
        let sent_from = languages::Menu::new(true, &shown_config.sent_source_language);
        let sent_to = languages::Menu::new(false, &shown_config.sent_target_language);
        items.extend([
            SettingsItem::Section { title: "Messages you read", subtitle: "Right-click a message, then Translate" },
            SettingsItem::Choice {
                id: "source",
                title: "From",
                subtitle: "",
                options: &read_from.labels,
                chosen: read_from.chosen,
            },
            SettingsItem::Choice {
                id: "target",
                title: "To",
                subtitle: "",
                options: &read_to.labels,
                chosen: read_to.chosen,
            },
            SettingsItem::Section {
                title: "Messages you send",
                subtitle: "Also on the language button beside the message box",
            },
            SettingsItem::Switch {
                id: "auto_translate",
                title: "Translate what I send",
                subtitle: if can_send { "" } else { CANNOT_SEND },
                checked: shown_config.auto_translate && can_send,
            },
            SettingsItem::Choice {
                id: "sent_source",
                title: "From",
                subtitle: "",
                options: &sent_from.labels,
                chosen: sent_from.chosen,
            },
            SettingsItem::Choice {
                id: "sent_target",
                title: "To",
                subtitle: "",
                options: &sent_to.labels,
                chosen: sent_to.chosen,
            },
        ]);
        let problem = config.as_ref().err().map(|error| (*error).to_owned()).unwrap_or(status);
        if !problem.is_empty() {
            items.push(SettingsItem::Text { title: "Could not do that", subtitle: &problem });
        }
        let result = self.settings.set_items(&items);
        if result.is_ok() {
            *shown = key;
        }
        result
    }

    /// Changes the settings file with `change`.
    fn change(&self, change: impl FnOnce(&mut Config)) -> Result<(), String> {
        let mut config = self.load()?;
        change(&mut config);
        config.validate()?;
        self.store(&config)?;
        Ok(())
    }

    fn saved(&self, provider: Provider) -> Result<Option<Vec<u8>>, Status> {
        self.host
            .storage()?
            .begin_read(NAMESPACE)?
            .get(provider.secret().as_bytes())
    }

    fn credential_status(&self, provider: Provider) -> &'static str {
        if !provider.needs_credential() {
            return "No key needed";
        }
        match self.saved(provider) {
            Ok(Some(_)) => "Saved. Paste another to replace it",
            Ok(None) if std::env::var_os(provider.environment()).is_some() => {
                "Read from the environment. Paste one to use it instead"
            }
            Ok(None) => "Not set",
            Err(_) => "The saved key could not be read.",
        }
    }

    fn credential(&self, provider: Provider) -> Result<Zeroizing<String>, String> {
        if !provider.needs_credential() {
            return Ok(Zeroizing::new(String::new()));
        }
        let failed = || "Could not open the saved credential.".to_owned();
        let value = if let Some(sealed) = self.saved(provider).map_err(|_| failed())? {
            let secrets = self.host.secrets().map_err(|_| failed())?;
            let secret = secrets
                .unprotect(provider.secret(), &sealed)
                .map_err(|_| failed())?;
            Zeroizing::new(
                std::str::from_utf8(&secret)
                    .map_err(|_| failed())?
                    .to_owned(),
            )
        } else {
            Zeroizing::new(std::env::var(provider.environment()).unwrap_or_default())
        };
        if !provider.valid_credential(value.trim()) {
            return Err(format!(
                "Set a valid {} credential in Translate settings.",
                provider.label()
            ));
        }
        Ok(value)
    }

    fn save(&self, provider: Provider, text: &str) -> Result<(), String> {
        let text = text.trim();
        if !provider.valid_credential(text) {
            return Err(format!("That is not a {} key.", provider.label()));
        }
        let failed = |_| "Could not store the key.".to_owned();
        let secrets = self.host.secrets().map_err(failed)?;
        let sealed = secrets
            .protect(provider.secret(), text.as_bytes())
            .map_err(failed)?;
        let mut tx = self
            .host
            .storage()
            .map_err(failed)?
            .begin_write(NAMESPACE)
            .map_err(failed)?;
        tx.put(provider.secret().as_bytes(), &sealed)
            .map_err(failed)?;
        tx.commit().map_err(failed)
    }

    fn remove(&self, provider: Provider) -> Result<(), String> {
        let failed = |_| "Could not forget the saved key.".to_owned();
        let mut tx = self
            .host
            .storage()
            .map_err(failed)?
            .begin_write(NAMESPACE)
            .map_err(failed)?;
        tx.delete(provider.secret().as_bytes()).map_err(failed)?;
        tx.commit().map_err(failed)
    }

    fn report(&self, status: String) {
        *self.status.lock().unwrap_or_else(PoisonError::into_inner) = status;
        let _ = self.refresh();
    }

    fn on_send(&self, outgoing: &Outgoing<'_>) -> Option<String> {
        if outgoing.message != 0 {
            return None;
        }
        let config = self.load().ok()?;
        if !config.auto_translate {
            return None;
        }
        let settings = serde_json::to_string(&config).unwrap_or_default();
        rewrite_content(outgoing.body, |content| {
            if !should_auto_translate(content) {
                return None;
            }
            if let Some(translated) = self.sent_before(&settings, content) {
                return Some(translated);
            }
            let credential = match self.credential(config.provider) {
                Ok(credential) => credential,
                Err(error) => {
                    self.host.log(LogLevel::WARN, &error);
                    self.report(error);
                    return None;
                }
            };
            match provider::translate_with(
                self.net,
                &config,
                credential.trim(),
                &config.sent_source_language,
                &config.sent_target_language,
                content,
                SEND_TIMEOUT,
            ) {
                Ok(translated) => {
                    self.remember_sent(settings, content, &translated);
                    Some(translated)
                }
                Err(error) => {
                    self.host.log(LogLevel::WARN, &error);
                    self.report(error);
                    None
                }
            }
        })
    }

    /// What `text` was translated to with these settings, if lately.
    fn sent_before(&self, settings: &str, text: &str) -> Option<String> {
        let mut sent = self.sent.lock().unwrap_or_else(PoisonError::into_inner);
        sent.retain(|sent| sent.at.elapsed() < SENT_FOR);
        sent.iter().rev().find(|sent| sent.settings == settings && sent.text == text).map(|sent| sent.translated.clone())
    }

    fn remember_sent(&self, settings: String, text: &str, translated: &str) {
        let mut sent = self.sent.lock().unwrap_or_else(PoisonError::into_inner);
        if sent.len() == SENT_KEPT {
            sent.pop_front();
        }
        sent.push_back(Sent { settings, text: text.to_owned(), translated: translated.to_owned(), at: Instant::now() });
    }

    fn run(&self, request: PcOp, text: &str) {
        if !self.translation.is_active(request) {
            return;
        }
        let result = (|| {
            let config = self.load()?;
            let credential = self.credential(config.provider)?;
            provider::translate(self.net, &config, credential.trim(), text)
        })();
        // The answer of a request nobody waits for any more is dropped.
        if !self.translation.is_active(request) {
            let _ = self.translation.finish(request, None);
            return;
        }
        match result {
            Ok(translated) => {
                let _ = self.translation.finish(request, Some(&translated));
            }
            Err(error) => {
                if self.translation.finish(request, None).is_ok() {
                    self.host.log(LogLevel::WARN, &error);
                    self.report(error);
                }
            }
        }
    }
}

unsafe extern "C" fn on_translate(user: *mut c_void, request: PcOp, text: PcStr) -> Status {
    std::panic::catch_unwind(|| {
        // SAFETY: the lifecycle keeps the state and borrowed input alive.
        let state = unsafe { &*user.cast::<Arc<State>>() }.clone();
        let Ok(text) = (unsafe { text.as_str() }) else {
            return INVALID_ARGUMENT;
        };
        let text = text.to_owned();
        match state
            .host
            .tasks()
            .and_then(|tasks| tasks.spawn(move || state.run(request, &text)))
        {
            Ok(task) => {
                task.detach();
                OK
            }
            Err(status) => status,
        }
    })
    .unwrap_or(PLUGIN_PANICKED)
}

/// The reasoning efforts offered for OpenAI, `None` leaving it to the model.
const EFFORTS: [Option<&str>; 7] =
    [None, Some("none"), Some("minimal"), Some("low"), Some("medium"), Some("high"), Some("xhigh")];
const EFFORT_LABELS: [&str; 7] = ["Default", "None", "Minimal", "Low", "Medium", "High", "Highest"];

unsafe extern "C" fn on_settings(user: *mut c_void, id: PcStr, channel: u64, value: u8) {
    let _ = std::panic::catch_unwind(|| {
        // SAFETY: the lifecycle keeps the state and borrowed input alive.
        let state = unsafe { &*user.cast::<Arc<State>>() };
        let Ok(id) = (unsafe { id.as_str() }) else {
            return;
        };
        if channel != 0 {
            *state.open_channel.lock().unwrap_or_else(PoisonError::into_inner) = channel;
        }
        if id == COMPOSER_EVENT_ID {
            state.publish_composer_menu(channel, &state.load());
            return;
        }
        let typed = || {
            state
                .settings
                .input_text(id, channel)
                .map(|text| Zeroizing::new(text.trim().to_owned()))
                .map_err(|_| "Could not read what you typed.".to_owned())
        };
        // A dropdown's option, as the language it stands for. The option
        // past the list is the code already set: nothing to change.
        let language = |detect: bool| languages::picked(detect, usize::from(value)).map(str::to_owned);
        let result = match id {
            "auto_translate" if !state.can_send.load(Ordering::Relaxed) => Err(CANNOT_SEND.to_owned()),
            "auto_translate" => state.change(|config| config.auto_translate = value != 0),
            "source" | "sent_source" | "target" | "sent_target" => {
                let Some(code) = language(id.ends_with("source")) else { return };
                state.change(|config| match id {
                    "source" => config.source_language = code,
                    "sent_source" => config.sent_source_language = code,
                    "target" => config.target_language = code,
                    _ => config.sent_target_language = code,
                })
            }
            "provider" => match Provider::ALL.get(usize::from(value)) {
                Some(&provider) => state.change(|config| {
                    config.provider = provider;
                    // A model name that was never needed until now.
                    if config.validate().is_err() {
                        let default = Config::default();
                        config.openai_model = default.openai_model;
                        config.openai_reasoning_effort = default.openai_reasoning_effort;
                    }
                }),
                None => return,
            },
            "key" => state.load().map_err(str::to_owned).and_then(|config| {
                let text = typed()?;
                if text.is_empty() {
                    return Ok(());
                }
                state.save(config.provider, &text)
            }),
            "remove" => state.load().map_err(str::to_owned).and_then(|config| state.remove(config.provider)),
            "model" => typed().and_then(|text| state.change(|config| config.openai_model = text.to_string())),
            "effort" => match EFFORTS.get(usize::from(value)) {
                Some(effort) => state.change(|config| config.openai_reasoning_effort = effort.map(str::to_owned)),
                None => return,
            },
            _ => return,
        };
        // What went wrong stays on the page and in the menu until the
        // next change; a change that worked shows as itself.
        state.report(result.err().unwrap_or_default());
    });
}

export_plugin! {
    type: Translate,
    id: "protonncord.translate",
    name: "Translate",
    version: "0.4.10",
    capabilities: ["translation", "send", "settings", "storage", "secrets", "tasks", "net"]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rewrites_message_content_and_skips_commands_and_pcem() {
        let out = rewrite_content(r#"{"content":"hello","flags":0}"#, |c| Some(format!("{c}!"))).unwrap();
        let val: serde_json::Value = serde_json::from_str(&out).unwrap();
        assert_eq!(val["content"], "hello!");
        assert_eq!(val["flags"], 0);
        assert!(rewrite_content(r#"{"content":"same"}"#, |c| Some(c.to_owned())).is_none());

        assert!(should_auto_translate("bonjour"));
        assert!(!should_auto_translate("   "));
        assert!(!should_auto_translate("/giphy cat"));
        assert!(!should_auto_translate("PCEM1:abc123"));
        assert!(!should_auto_translate("PCEM3:[\"abc\"]"));
        assert!(!should_auto_translate("PCEK1:{\"v\":1}"));
    }
}
