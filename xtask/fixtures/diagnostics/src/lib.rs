use protoncord_phoenix_api::{
    DENIED, ERROR, FeatureKind, FeatureState, Host, LogLevel, PcStr, Plugin, SettingsItem, Status,
    TaskHandle, TimerAction, Window, export_plugin,
};
use std::{
    ffi::c_void,
    fs,
    sync::{
        Mutex, PoisonError,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, SystemTime, UNIX_EPOCH},
};

struct Diagnostics {
    checks: Box<Checks>,
    window: Window,
    startup_task: Option<TaskHandle>,
    oneshot_timer: Option<TaskHandle>,
    heartbeat: Option<TaskHandle>,
}

struct Checks {
    host: Host,
    running: Mutex<()>,
    /// The page's switch. It starts off each time the plugin starts, so a
    /// test can tell that the host handed over what was switched meanwhile.
    example: AtomicBool,
    /// What the page last said of the checks.
    result: Mutex<String>,
}

impl Checks {
    fn check_features(&self) -> Result<(usize, usize), Status> {
        let features = self.host.features()?;
        let all = features.list()?;
        let available = all
            .iter()
            .filter(|item| {
                item.kind == FeatureKind::Interface && item.state == FeatureState::Available
            })
            .count();
        let unsupported = all
            .iter()
            .filter(|item| {
                item.kind == FeatureKind::Interface && item.state == FeatureState::Unsupported
            })
            .count();
        let storage_feature = features.get("protoncord.storage")?.ok_or(ERROR)?;
        if storage_feature.state != FeatureState::Available {
            return Err(ERROR);
        }
        self.host.log(
            LogLevel::INFO,
            &format!("features: {available} interfaces available, {unsupported} roadmap interfaces unsupported"),
        );
        Ok((available, unsupported))
    }

    fn check_storage(&self, started_ms: u128) -> Result<u64, Status> {
        let storage = self.host.storage()?;
        let mut tx = storage.begin_write("diagnostics")?;
        let previous = tx
            .get(b"start_count")?
            .and_then(|bytes| bytes.try_into().ok())
            .map_or(0u64, u64::from_le_bytes);
        let count = previous.saturating_add(1);
        tx.put(b"start_count", count.to_le_bytes())?;
        tx.put(b"last_started_unix_ms", started_ms.to_le_bytes())?;
        let prefixed = tx.list_prefix(b"start_")?;
        if !prefixed.iter().any(|key| key.as_slice() == b"start_count") {
            return Err(ERROR);
        }
        tx.commit()?;

        // Verify an aborted transaction leaves committed state intact.
        let mut aborted = storage.begin_write("diagnostics")?;
        aborted.put(b"aborted_probe", b"discarded")?;
        aborted.abort()?;

        let reader = storage.begin_read("diagnostics")?;
        if reader.get(b"aborted_probe")?.is_some() {
            return Err(ERROR);
        }
        drop(reader);

        self.host.log(
            LogLevel::INFO,
            &format!("storage: committed diagnostics start_count={count}"),
        );
        Ok(count)
    }

    fn check_secrets(&self) -> Result<(), Status> {
        let secrets = self.host.secrets()?;
        let payload = b"protoncord-diagnostics-probe";
        let sealed = secrets.protect("diagnostics.probe", payload)?;
        let opened = secrets.unprotect("diagnostics.probe", &sealed)?;
        if opened.as_slice() != payload {
            return Err(ERROR);
        }
        if secrets.unprotect("diagnostics.wrong", &sealed).err() != Some(DENIED) {
            return Err(ERROR);
        }
        self.host.log(
            LogLevel::INFO,
            "secrets: DPAPI round-trip and wrong-purpose rejection verified",
        );
        Ok(())
    }

    fn run(&self) -> Result<(), Status> {
        let Ok(_guard) = self.running.try_lock() else {
            return Ok(());
        };
        let started = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |duration| duration.as_millis());
        let (available, unsupported) = self.check_features()?;
        let count = self.check_storage(started)?;
        self.check_secrets()?;
        fs::write(
            self.host.data_dir()?.join("last-start.txt"),
            format!("started_unix_ms={started}\nabi=1.2\nstart_count={count}\n"),
        )
        .map_err(|_| ERROR)?;
        self.publish(&format!("Checks passed. {available} interfaces available, {unsupported} planned. Storage and Windows encryption verified."))
    }

    fn publish(&self, result: &str) -> Result<(), Status> {
        *self.result.lock().unwrap_or_else(PoisonError::into_inner) = result.to_owned();
        let settings = self.host.settings()?;
        settings.publish_page("Diagnostics", "Check the local plugin runtime.")?;
        settings.set_items(&[
            SettingsItem::Button {
                id: "check",
                title: "Runtime checks",
                label: "Run checks",
                subtitle: result,
            },
            SettingsItem::Switch {
                id: "example",
                title: "Example switch",
                subtitle: "Says in the log when it is changed",
                checked: self.example.load(Ordering::Acquire),
            },
        ])
    }

    fn switched(&self, on: bool) {
        self.example.store(on, Ordering::Release);
        self.host.log(LogLevel::INFO, if on { "settings: example switched on" } else { "settings: example switched off" });
        let result = self.result.lock().unwrap_or_else(PoisonError::into_inner).clone();
        let _ = self.publish(&result);
    }
}

unsafe extern "C" fn on_event(context: *mut c_void, id: PcStr, _: u64, value: u8) {
    let _ = std::panic::catch_unwind(|| {
        // The plugin owns this stable allocation through host generation drain.
        let checks = unsafe { &*context.cast::<Checks>() };
        if unsafe { id.as_str() } == Ok("example") {
            checks.switched(value != 0);
        }
        if unsafe { id.as_str() } == Ok("check")
            && let Err(status) = checks.run()
        {
            let _ = checks.publish(&format!(
                "Checks failed ({status}). See the diagnostics log."
            ));
        }
    });
}

impl Diagnostics {
    fn start_tasks(&mut self) -> Result<(), Status> {
        let tasks = self.checks.host.tasks()?;
        let host = self.checks.host;
        self.startup_task = Some(tasks.spawn(move || {
            host.log(LogLevel::INFO, "tasks: worker task executed");
        })?);

        let host = self.checks.host;
        self.oneshot_timer = Some(tasks.after(Duration::from_millis(25), move || {
            host.log(LogLevel::INFO, "tasks: one-shot timer fired");
        })?);

        let host = self.checks.host;
        self.heartbeat = Some(tasks.every(
            Duration::from_secs(30),
            Duration::from_secs(30),
            move || {
                host.log(LogLevel::DEBUG, "tasks: repeating heartbeat tick");
                TimerAction::Continue
            },
        )?);
        Ok(())
    }
}

impl Plugin for Diagnostics {
    fn new(host: Host) -> Result<Self, Status> {
        let window = host.window()?;
        Ok(Self {
            checks: Box::new(Checks {
                host,
                running: Mutex::new(()),
                example: AtomicBool::new(false),
                result: Mutex::new(String::new()),
            }),
            window,
            startup_task: None,
            oneshot_timer: None,
            heartbeat: None,
        })
    }

    fn start(&mut self) -> Result<(), Status> {
        self.window.set_border_color(88, 101, 242)?;
        let settings = self.checks.host.settings()?;
        // SAFETY: Box keeps Checks at a stable address. The host revokes and
        // drains event callbacks before stop/destroy.
        unsafe {
            settings.set_handler(Some(on_event), (&raw const *self.checks).cast_mut().cast())?
        };
        // A plugin sees none of Phoenix's environment; a test asks for the
        // checks at startup with a file in the plugin's own folder.
        if self.checks.host.data_dir()?.join("self-test").exists() {
            self.checks.run()?;
            self.start_tasks()?;
        } else {
            self.checks
                .publish("Check interfaces, storage and Windows encryption on demand.")?;
        }
        self.checks.host.log(LogLevel::INFO, "diagnostics started");
        Ok(())
    }

    fn stop(&mut self) -> Result<(), Status> {
        self.startup_task = None;
        self.oneshot_timer = None;
        // Leave `heartbeat` to Drop during destroy to verify idempotent
        // teardown after host-side drain revocation.
        self.window.reset_border_color()?;
        self.checks.host.log(LogLevel::INFO, "diagnostics stopped");
        Ok(())
    }
}

export_plugin! {
    type: Diagnostics,
    id: "protoncord.diagnostics",
    name: "ProtonCord Diagnostics",
    version: "0.2.0",
    capabilities: ["window", "settings", "features", "tasks", "storage", "secrets"]
}
