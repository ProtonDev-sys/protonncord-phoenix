#![cfg(windows)]

mod provider;

use protoncord_phoenix_api::{
    Desktop, ERROR, Host, INVALID_ARGUMENT, LogLevel, Net, OK, PLUGIN_PANICKED, PcOp, PcStr, Plugin,
    Settings, SettingsItem, Status, TaskHandle, TimerAction, Translation, export_plugin,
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
    desktop: Desktop,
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
            desktop: host.desktop()?,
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
        Ok(format!("Translating with {}.", provider.label()))
    }

    fn refresh(&self) -> Result<(), Status> {
        let config = self.load();
        let languages = match &config {
            Ok(config) => format!(
                "{} → {}{}",
                config.source_language,
                config.target_language,
                if matches!(config.provider, Provider::OpenAi) {
                    format!(" · model {}", config.openai_model)
                } else {
                    String::new()
                }
            ),
            Err(error) => (*error).to_owned(),
        };
        let current = config.as_ref().ok().map(|config| config.provider);
        let credential = current.map(|provider| self.credential_status(provider));
        let status = self.status.lock().unwrap_or_else(PoisonError::into_inner).clone();
        let key = format!(
            "{:?}|{languages}|{credential:?}|{status}",
            current.map(Provider::id)
        );
        let mut shown = self.shown.lock().unwrap_or_else(PoisonError::into_inner);
        if *shown == key {
            return Ok(());
        }
        let mut items = vec![SettingsItem::Section {
            title: "Provider",
            subtitle: "",
        }];
        items.extend(Provider::ALL.iter().map(|&provider| SettingsItem::Switch {
            id: provider.id(),
            title: provider.label(),
            subtitle: provider.about(),
            checked: current.is_some_and(|current| current.id() == provider.id()),
        }));
        items.push(SettingsItem::Section {
            title: "Options",
            subtitle: "",
        });
        items.push(SettingsItem::Button {
            id: "config",
            title: "Languages",
            subtitle: &languages,
            label: "Edit settings file",
        });
        if let (Some(provider), Some(credential)) = (current, credential)
            && provider.needs_credential()
        {
            items.push(SettingsItem::Button {
                id: "save",
                title: "Key",
                subtitle: credential,
                label: "Save from clipboard",
            });
            items.push(SettingsItem::Button {
                id: "remove",
                title: "Remove saved key",
                subtitle: "",
                label: "Remove",
            });
        }
        if !status.is_empty() {
            items.push(SettingsItem::Text {
                title: "Latest action",
                subtitle: &status,
            });
        }
        let result = self.settings.set_items(&items);
        if result.is_ok() {
            *shown = key;
        }
        result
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
            Ok(Some(_)) => "Saved",
            Ok(None) if std::env::var_os(provider.environment()).is_some() => {
                "Set in the environment"
            }
            Ok(None) => "Copy it, then save",
            Err(_) => "Couldn't read the saved key",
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

    fn save(&self, provider: Provider) -> Result<(), String> {
        let text = Zeroizing::new(
            self.desktop
                .clipboard_text()
                .map_err(|_| "Could not read the clipboard.")?
                .ok_or("Copy a provider credential to the clipboard first.")?,
        );
        let text = text.trim();
        if !provider.valid_credential(text) {
            return Err("The clipboard does not contain a valid credential.".into());
        }
        let failed = |_| "Could not store the provider credential.".to_owned();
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
        let failed = |_| "Could not remove the saved credential.".to_owned();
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

unsafe extern "C" fn on_settings(user: *mut c_void, id: PcStr, _: u64, value: u8) {
    let _ = std::panic::catch_unwind(|| {
        // SAFETY: the lifecycle keeps the state and borrowed input alive.
        let state = unsafe { &*user.cast::<Arc<State>>() };
        let Ok(id) = (unsafe { id.as_str() }) else {
            return;
        };
        let result = match id {
            "config" => state
                .desktop
                .edit_file(CONFIG)
                .map(|()| String::new())
                .map_err(|_| "Could not open the settings file.".into()),
            _ if let Some(provider) = Provider::ALL.into_iter().find(|provider| provider.id() == id) => {
                // Switching the current provider off leaves it selected: one
                // is always in use, so redraw its switch as on.
                if value == 0 {
                    state.shown.lock().unwrap_or_else(PoisonError::into_inner).clear();
                    let _ = state.refresh();
                    return;
                }
                state.set_provider(provider)
            }
            "save" => state
                .load()
                .map_err(str::to_owned)
                .and_then(|config| state.save(config.provider))
                .map(|()| "Saved the provider credential.".into()),
            "remove" => state
                .load()
                .map_err(str::to_owned)
                .and_then(|config| state.remove(config.provider))
                .map(|()| "Removed the saved credential.".into()),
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
    capabilities: ["translation", "settings", "storage", "secrets", "tasks", "net", "desktop"]
}
