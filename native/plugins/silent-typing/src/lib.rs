//! SilentTyping: Vencord's plugin of the same name for Phoenix. While it
//! hides typing, Phoenix's typing requests never reach Discord, so nobody
//! sees "is typing" for you. A button beside the message box turns hiding
//! on and off.

use protoncord_phoenix_api::{
    COMPOSER_ACTIVE, COMPOSER_EVENT_ID, COMPOSER_HIDDEN, COMPOSER_NEUTRAL, Host, PcStr, Plugin, REQUEST_STOP,
    Requests, Settings, SettingsItem, Status, export_plugin,
};
use std::{
    ffi::c_void,
    sync::{Mutex, PoisonError},
};

const NAMESPACE: &str = "settings";
/// Where Phoenix says the user is typing in a conversation.
const TYPING: &str = "/channels/*/typing";

#[derive(Clone, Copy)]
struct State {
    hide: bool,
    button: bool,
}

struct SilentTyping {
    host: Host,
    settings: Settings,
    requests: Requests,
    state: Mutex<State>,
}

impl SilentTyping {
    fn apply(&self, state: State) -> Result<(), Status> {
        let rules: &[(&str, u32)] = if state.hide { &[(TYPING, REQUEST_STOP)] } else { &[] };
        self.requests.set_rules(rules)?;
        let (look, icon, tooltip) = match (state.button, state.hide) {
            (false, _) => return self.settings.set_composer(0, COMPOSER_HIDDEN, ""),
            (true, true) => (COMPOSER_ACTIVE, "EyeSlash", "Typing is hidden"),
            (true, false) => (COMPOSER_NEUTRAL, "Keyboard", "Typing is shown"),
        };
        // An older Phoenix without either icon keeps the lock.
        let _ = self.settings.set_composer_icon(icon);
        self.settings.set_composer(0, look, tooltip)
    }

    fn publish(&self, state: State) -> Result<(), Status> {
        self.settings.set_items(&[
            SettingsItem::Section { title: "Typing", subtitle: "" },
            SettingsItem::Switch {
                id: "hide",
                title: "Hide that you are typing",
                subtitle: "Nobody sees you typing",
                checked: state.hide,
            },
            SettingsItem::Switch {
                id: "button",
                title: "Composer button",
                subtitle: "A button beside the message box turns hiding on and off",
                checked: state.button,
            },
        ])
    }

    fn save(&self, state: State) -> Result<(), Status> {
        let mut tx = self.host.storage()?.begin_write(NAMESPACE)?;
        tx.put(b"state", [u8::from(state.hide), u8::from(state.button)])?;
        tx.commit()
    }

    fn change(&self, change: impl FnOnce(&mut State)) {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let mut next = *state;
        change(&mut next);
        if self.apply(next).and_then(|()| self.save(next)).is_ok() {
            *state = next;
        } else {
            let _ = self.apply(*state);
        }
        let _ = self.publish(*state);
    }
}

impl Plugin for SilentTyping {
    fn new(host: Host) -> Result<Self, Status> {
        let stored = host.storage()?.begin_read(NAMESPACE)?.get(b"state")?;
        let state = match stored.as_deref() {
            Some([hide, button]) => State { hide: *hide != 0, button: *button != 0 },
            _ => State { hide: true, button: true },
        };
        Ok(Self { host, settings: host.settings()?, requests: host.requests()?, state: Mutex::new(state) })
    }

    fn start(&mut self) -> Result<(), Status> {
        let state = *self.state.lock().unwrap_or_else(PoisonError::into_inner);
        self.settings.publish_page("SilentTyping", "Hides that you are typing.")?;
        self.publish(state)?;
        // SAFETY: the plugin instance outlives the registration; the host
        // drains events before dropping it.
        unsafe { self.settings.set_handler(Some(on_action), (self as *mut Self).cast())? };
        self.apply(state)
    }
}

unsafe extern "C" fn on_action(user: *mut c_void, id: PcStr, _channel: u64, value: u8) {
    let _ = std::panic::catch_unwind(|| {
        // SAFETY: the user pointer is the plugin instance.
        let plugin = unsafe { &*user.cast::<SilentTyping>() };
        let Ok(id) = (unsafe { id.as_str() }) else { return };
        match id {
            "hide" => plugin.change(|state| state.hide = value != 0),
            "button" => plugin.change(|state| state.button = value != 0),
            COMPOSER_EVENT_ID => plugin.change(|state| state.hide = !state.hide),
            _ => {}
        }
    });
}

export_plugin! {
    type: SilentTyping,
    id: "protonncord.silent-typing",
    name: "SilentTyping",
    version: "0.1.0",
    capabilities: ["requests", "settings", "storage"]
}
