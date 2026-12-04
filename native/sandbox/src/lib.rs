//! Runs each plugin in a process of its own that can reach nothing but the
//! plugin API.
//!
//! A plugin is a DLL, as it always was. It is no longer loaded into the
//! host, where it could do anything Discord can; `protoncord-plugin.exe`
//! loads it instead, inside a sandbox ([`launch`]), and gives it the same
//! plugin API, whose every function is a message to the host ([`inside`],
//! [`outside`], over a [`link`]). What it may ask the host for is what the
//! user approved ([`grants`]).

pub mod grants;
pub mod inside;
pub mod launch;
pub mod link;
pub mod outside;
pub mod protocol;
pub mod wire;
