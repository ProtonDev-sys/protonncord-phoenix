//! The process a plugin runs in. The host starts it inside a sandbox with
//! two links, loads the plugin's DLL into it and calls it from there on.

// No console: Windows would start a second process to hold one, and this
// process is not allowed any.
#![windows_subsystem = "windows"]

use protoncord_sandbox::{inside, link};

fn main() {
    let handles: Vec<u64> = std::env::args().skip(1).filter_map(|text| link::parse_handle(&text)).collect();
    let [served_read, served_write, asked_read, asked_write] = handles[..] else {
        // Started by hand: there is nothing to do without a host.
        std::process::exit(2);
    };
    // SAFETY: the host passes exactly the handles of the two links it made
    // for this process.
    unsafe { inside::run((served_read, served_write), (asked_read, asked_write)) };
}
