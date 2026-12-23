//! SecretRingTone: Vencord's SecretRingToneEnabler for Phoenix. Phoenix
//! rings for an incoming call with `call_ringing`, and only now and then
//! with its secret ringtone; this has it always play the secret one,
//! `call_ringing_beat`, or the Snow Halation theme. Phoenix's seasonal
//! ringtones are left as they are.

use protoncord_phoenix_api::{
    Host, PcStr, Plugin, Status, export_plugin,
    options::{Opt, Options},
};
use std::{ffi::c_void, sync::Arc};

const TITLE: &str = "SecretRingTone";
const DESCRIPTION: &str = "Incoming calls always ring with one of Discord's secret ringtones.";
const SNOW: &str = "Snow Halation";
// The ID is from when it was a switch.
const OPTIONS: &[Opt] = &[Opt::choice("snow", "Ringtone", "", &["Beat", SNOW], "Beat")];
const RINGING: &str = "call_ringing";

/// Phoenix's sound played for an incoming call.
fn ringtone(snow: bool) -> &'static str {
    if snow { "call_ringing_snow_halation" } else { "call_ringing_beat" }
}

struct SecretRingTone {
    host: Host,
    options: Arc<Options>,
}

impl SecretRingTone {
    fn ring(&self) -> Result<(), Status> {
        self.host.audio()?.use_sound(RINGING, ringtone(self.options.text("snow") == SNOW))
    }
}

impl Plugin for SecretRingTone {
    fn new(host: Host) -> Result<Self, Status> {
        Ok(Self { host, options: Arc::new(Options::load(host, OPTIONS)?) })
    }

    fn start(&mut self) -> Result<(), Status> {
        self.options.publish(TITLE, DESCRIPTION)?;
        // SAFETY: the plugin instance outlives the registration; the host
        // drains events before dropping it.
        unsafe { self.options.settings().set_handler(Some(on_event), (self as *mut Self).cast())? };
        self.ring()
    }
}

unsafe extern "C" fn on_event(user: *mut c_void, id: PcStr, _channel: u64, value: u8) {
    let _ = std::panic::catch_unwind(|| {
        // SAFETY: the user pointer is the plugin instance.
        let plugin = unsafe { &*user.cast::<SecretRingTone>() };
        if let Ok(id) = unsafe { id.as_str() }
            && plugin.options.handle(id, value) == Ok(true)
            && plugin.ring().is_err()
        {
            plugin.options.set_notice("Could not change the ringtone.");
        }
    });
}

export_plugin! {
    type: SecretRingTone,
    id: "protonncord.secret-ring-tone",
    name: "SecretRingTone",
    version: "0.1.0",
    capabilities: ["audio", "settings", "storage"]
}

#[cfg(test)]
mod tests {
    #[test]
    fn rings_with_a_secret_sound() {
        assert_eq!(super::ringtone(false), "call_ringing_beat");
        assert_eq!(super::ringtone(true), "call_ringing_snow_halation");
        assert!(protoncord_phoenix_api::is_sound_name(super::ringtone(true)));
    }
}
