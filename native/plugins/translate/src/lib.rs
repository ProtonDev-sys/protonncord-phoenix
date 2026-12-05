#![cfg(windows)]

mod provider;

use protoncord_phoenix_api::{
    ERROR, Host, INVALID_ARGUMENT, LogLevel, Net, OK, PLUGIN_PANICKED, PcOp, PcStr, Plugin, Settings,
    SettingsItem, Status, TaskHandle, TimerAction, Translation, export_plugin,
};
use provider::{Config, Provider};
use std::{
    ffi::c_void,
    fs::{self, OpenOptions},
    io::{self, Read, Write},
    path::{Path, PathBuf},
    sync::{Arc, Mutex, PoisonError},
    time::{Duration, SystemTime},
};
use zeroize::Zeroizing;

const NAMESPACE: &str = "credentials";
/// The settings file, by its name in the plugin's data folder.
const CONFIG: &str = "settings.json";
const CONFIG_LIMIT: u64 = 8192;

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
        }), None))
    }

    fn start(&mut self) -> Result<(), Status> {
        if ensure_config(&self.0.config).is_err() {
            return Err(ERROR);
        }
        self.0.migrate();
        self.0.settings.publish_page("Translate", "Right-click a message, then Translate.")?;
        self.0.refresh()?;
        let user = (&raw const self.0).cast_mut().cast();
        // SAFETY: the instance owns this Arc until after all UI callbacks are drained.
        unsafe {
            self.0.settings.set_handler(Some(on_settings), user)?;
            self.0.translation.set_raw_handler(Some(on_translate), user)?;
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

    fn set_provider(&self, provider: Provider) -> Result<String, String> {
        let mut config = self.load()?;
        config.provider = provider;
        self.store(&config)?;
        Ok(String::new())
    }

    fn refresh(&self) -> Result<(), Status> {
        let config = self.load();
        let status = self.status.lock().unwrap_or_else(PoisonError::into_inner).clone();
        let (provider, credential) = match &config {
            Ok(config) => (config.provider, self.credential_status(config.provider)),
            Err(_) => (Provider::default(), ""),
        };
        let key = format!(
            "{:?}|{credential}|{status}",
            config.as_ref().map(|config| (
                config.provider.id(),
                &config.source_language,
                &config.target_language,
                &config.openai_model,
                &config.openai_reasoning_effort
            ))
        );
        let mut shown = self.shown.lock().unwrap_or_else(PoisonError::into_inner);
        if *shown == key {
            return Ok(());
        }
        let labels: Vec<&str> = Provider::ALL.iter().map(|provider| provider.label()).collect();
        let chosen = Provider::ALL.iter().position(|each| each.id() == provider.id()).unwrap_or(0);
        let key_title = format!("{} key", provider.label());
        let mut items = vec![
            SettingsItem::Section { title: "Service", subtitle: "" },
            SettingsItem::Choice {
                id: "provider",
                title: "Translate with",
                subtitle: provider.about(),
                options: &labels,
                chosen,
            },
        ];
        if provider.needs_credential() {
            items.push(SettingsItem::Input {
                id: "key",
                title: &key_title,
                subtitle: credential,
                value: "",
                secret: true,
            });
            if matches!(self.saved(provider), Ok(Some(_))) {
                items.push(SettingsItem::Button {
                    id: "remove",
                    title: "Forget the saved key",
                    subtitle: "",
                    label: "Forget",
                });
            }
        }
        let (source, target, model, effort) = match &config {
            Ok(config) => (
                config.source_language.as_str(),
                config.target_language.as_str(),
                config.openai_model.as_str(),
                config.openai_reasoning_effort.as_deref(),
            ),
            Err(_) => ("auto", "en", "", None),
        };
        items.extend([
            SettingsItem::Section { title: "Languages", subtitle: "Codes such as en, de or pt-BR." },
            SettingsItem::Input {
                id: "source",
                title: "From",
                subtitle: "auto works out the message's own language.",
                value: source,
                secret: false,
            },
            SettingsItem::Input { id: "target", title: "To", subtitle: "", value: target, secret: false },
        ]);
        if matches!(provider, Provider::OpenAi) {
            items.extend([
                SettingsItem::Section { title: "OpenAI", subtitle: "" },
                SettingsItem::Input { id: "model", title: "Model", subtitle: "", value: model, secret: false },
                SettingsItem::Choice {
                    id: "effort",
                    title: "Reasoning",
                    subtitle: "Less is quicker.",
                    options: &EFFORT_LABELS,
                    chosen: EFFORTS.iter().position(|each| *each == effort).unwrap_or(0),
                },
            ]);
        }
        let problem = config.as_ref().err().map(|error| (*error).to_owned()).unwrap_or(status);
        if !problem.is_empty() {
            items.push(SettingsItem::Text { title: "", subtitle: &problem });
        }
        let result = self.settings.set_items(&items);
        if result.is_ok() {
            *shown = key;
        }
        result
    }

    /// Changes the settings file with `change`, then says what it did.
    fn change(&self, change: impl FnOnce(&mut Config), done: &str) -> Result<String, String> {
        let mut config = self.load()?;
        change(&mut config);
        config.validate()?;
        self.store(&config)?;
        Ok(done.to_owned())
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
            Ok(Some(_)) => "Saved. Paste another to replace it.",
            Ok(None) if std::env::var_os(provider.environment()).is_some() => {
                "Read from the environment. Paste one to use it instead."
            }
            Ok(None) => "Not set: paste yours here.",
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

unsafe extern "C" fn on_settings(user: *mut c_void, id: PcStr, _: u64, value: u8) {
    let _ = std::panic::catch_unwind(|| {
        // SAFETY: the lifecycle keeps the state and borrowed input alive.
        let state = unsafe { &*user.cast::<Arc<State>>() };
        let Ok(id) = (unsafe { id.as_str() }) else {
            return;
        };
        let typed = || {
            state
                .settings
                .input_text(id, 0)
                .map(|text| Zeroizing::new(text.trim().to_owned()))
                .map_err(|_| "Could not read what you typed.".to_owned())
        };
        let result = match id {
            "provider" => match Provider::ALL.get(usize::from(value)) {
                Some(&provider) => state.set_provider(provider),
                None => return,
            },
            "key" => state.load().map_err(str::to_owned).and_then(|config| {
                let text = typed()?;
                if text.is_empty() {
                    return Ok(String::new());
                }
                state.save(config.provider, &text)?;
                Ok(format!("Saved your {} key.", config.provider.label()))
            }),
            "remove" => state
                .load()
                .map_err(str::to_owned)
                .and_then(|config| state.remove(config.provider))
                .map(|()| String::new()),
            "source" | "target" | "model" => typed().and_then(|text| {
                let text = text.to_string();
                state.change(
                    |config| match id {
                        "source" => config.source_language = text,
                        "target" => config.target_language = text,
                        _ => config.openai_model = text,
                    },
                    "",
                )
            }),
            "effort" => match EFFORTS.get(usize::from(value)) {
                Some(effort) => state.change(|config| config.openai_reasoning_effort = effort.map(str::to_owned), ""),
                None => return,
            },
            _ => return,
        };
        state.report(result.unwrap_or_else(|error| error));
    });
}

export_plugin! {
    type: Translate,
    id: "protonncord.translate",
    name: "Translate",
    version: "0.3.0",
    capabilities: ["translation", "settings", "storage", "secrets", "tasks", "net"]
}
