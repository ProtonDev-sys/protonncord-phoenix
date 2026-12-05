//! AutoZipper: Equicord's plugin of the same name for Phoenix. A file you
//! send whose extension is on your list goes inside a ZIP archive of the
//! same name: `design.psd` is sent as `design.zip`, holding `design.psd`.
//! The archive stores the file without compressing it.

use protoncord_phoenix_api::{
    Host, MAX_UPLOAD_FILE, PcStr, Plugin, Replacement, Status, export_plugin, file_extension, is_upload_name,
    options::{Opt, Options},
};
use protonncord_plugin_kit::zip;
use std::{ffi::c_void, sync::Arc};

const TITLE: &str = "AutoZipper";
const DESCRIPTION: &str = "Sends files of the types you list inside a ZIP archive.";
const OPTIONS: &[Opt] = &[
    Opt::section("Files", ""),
    Opt::text("extensions", "Extensions", "Files of these types are sent zipped, separated by commas", ".psd,.blend,.exe,.dmg,.app,.apk,.iso"),
];

/// The extensions listed, lowercase and without dots.
fn listed(setting: &str) -> Vec<String> {
    setting
        .split(',')
        .map(|extension| extension.trim().trim_start_matches('.').to_ascii_lowercase())
        .filter(|extension| !extension.is_empty())
        .collect()
}

/// The archive a file called `name` holding `bytes` is sent as, if its
/// extension is listed.
fn zipped(name: &str, bytes: &[u8], extensions: &[String]) -> Option<Replacement> {
    let extension = file_extension(name)?;
    if !extensions.contains(&extension) {
        return None;
    }
    let stem = &name[..name.len() - extension.len() - 1];
    let archive = zip::stored(&[(name.to_owned(), bytes.to_vec())])?;
    let archive_name = format!("{stem}.zip");
    (archive.len() <= MAX_UPLOAD_FILE && is_upload_name(&archive_name))
        .then_some(Replacement { name: Some(archive_name), bytes: Some(archive) })
}

struct AutoZipper {
    host: Host,
    options: Arc<Options>,
}

impl Plugin for AutoZipper {
    fn new(host: Host) -> Result<Self, Status> {
        Ok(Self { host, options: Arc::new(Options::load(host, OPTIONS)?) })
    }

    fn start(&mut self) -> Result<(), Status> {
        self.options.publish(TITLE, DESCRIPTION)?;
        // SAFETY: the plugin instance outlives the registration; the host
        // drains events before dropping it.
        unsafe { self.options.settings().set_handler(Some(on_event), (self as *mut Self).cast())? };
        let options = Arc::clone(&self.options);
        self.host.uploads()?.set(move |file| zipped(file.name, file.bytes, &listed(&options.text("extensions"))))
    }
}

unsafe extern "C" fn on_event(user: *mut c_void, id: PcStr, _channel: u64, value: u8) {
    let _ = std::panic::catch_unwind(|| {
        // SAFETY: the user pointer is the plugin instance.
        let plugin = unsafe { &*user.cast::<AutoZipper>() };
        if let Ok(id) = unsafe { id.as_str() } {
            let _ = plugin.options.handle(id, value);
        }
    });
}

export_plugin! {
    type: AutoZipper,
    id: "protonncord.auto-zipper",
    name: "AutoZipper",
    version: "0.1.0",
    capabilities: ["uploads", "settings", "storage", "desktop"]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn listed_files_are_zipped_under_their_own_name() {
        let extensions = listed(" .PSD, blend ,,.exe");
        assert_eq!(extensions, ["psd", "blend", "exe"]);
        let replacement = zipped("design.v2.PSD", b"layers", &extensions).unwrap();
        assert_eq!(replacement.name.as_deref(), Some("design.v2.zip"));
        let entries = zip::list(&replacement.bytes.unwrap()).unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].name, "design.v2.PSD");
        assert!(zipped("photo.png", b"x", &extensions).is_none());
        assert!(zipped("README", b"x", &extensions).is_none());
    }
}
