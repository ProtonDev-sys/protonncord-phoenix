//! Test only: stops the requests that send messages, so `cargo xtask
//! plugin-check requests-check` can show that a stopped request never
//! reaches Discord: the message it sends fails instead of arriving.

use protoncord_phoenix_api::{Host, Plugin, REQUEST_STOP, Status, export_plugin};

struct RequestsCheck {
    host: Host,
}

impl Plugin for RequestsCheck {
    fn new(host: Host) -> Result<Self, Status> {
        Ok(Self { host })
    }

    fn start(&mut self) -> Result<(), Status> {
        self.host.requests()?.set_rules(&[("/channels/*/messages", REQUEST_STOP)])
    }
}

export_plugin! {
    type: RequestsCheck,
    id: "protoncord.requests-check",
    name: "Requests check",
    version: "0.1.0",
    capabilities: ["requests"]
}
