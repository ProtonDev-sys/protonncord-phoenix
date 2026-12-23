//! FixFileExtensions: Equicord's plugin of the same name for Phoenix. A file
//! you send with a rare extension for a common format, such as `.jfif` or
//! `.m4b`, is renamed to the common extension, so Discord plays or shows it.

use protoncord_phoenix_api::{Host, Plugin, Replacement, Status, export_plugin, is_upload_name};

const DESCRIPTION: &str = "Renames files you send with rare extensions to the common one Discord plays or shows.";

/// Each common extension and the rare ones renamed to it, as Equicord has
/// them, with `.jfif` and the other JPEG names. Not the ones a new name
/// makes worse: Illustrator and EPS files are no SVG, which Discord does not
/// show anyway, and Ogg videos become a player with sound alone.
const EXTENSIONS: &[(&str, &[&str])] = &[
    ("ogg", &["oga", "spx", "aac", "wma"]),
    ("jpg", &["jfif", "jpe", "jif", "jfi", "pjpeg", "pjp", "bmp", "tiff", "tif"]),
    ("mp4", &["m4v", "m4p", "avi", "mkv", "wmv", "flv", "3gp"]),
    ("m4a", &["m4b", "m4r", "aiff"]),
    ("mov", &["movie", "qt", "asf", "rm", "rmvb"]),
    ("png", &["ico", "cur"]),
];

/// The name a file called `name` is sent under, if it changes.
fn fixed(name: &str) -> Option<String> {
    let (stem, extension) = name.rsplit_once('.')?;
    if stem.is_empty() {
        return None;
    }
    let extension = extension.to_ascii_lowercase();
    let (common, _) = EXTENSIONS.iter().find(|(_, rare)| rare.contains(&extension.as_str()))?;
    Some(format!("{stem}.{common}"))
}

struct FixFileExtensions {
    host: Host,
}

impl Plugin for FixFileExtensions {
    fn new(host: Host) -> Result<Self, Status> {
        Ok(Self { host })
    }

    fn start(&mut self) -> Result<(), Status> {
        let settings = self.host.settings()?;
        settings.publish_page("FixFileExtensions", DESCRIPTION)?;
        self.host.uploads()?.set(|file| {
            let name = fixed(file.name).filter(|name| is_upload_name(name))?;
            Some(Replacement { name: Some(name), bytes: None })
        })
    }
}

export_plugin! {
    type: FixFileExtensions,
    id: "protonncord.fix-file-extensions",
    name: "FixFileExtensions",
    version: "0.1.0",
    capabilities: ["uploads", "settings"]
}

#[cfg(test)]
mod tests {
    use super::fixed;

    #[test]
    fn rare_extensions_become_common_ones() {
        assert_eq!(fixed("cat.JFIF").as_deref(), Some("cat.jpg"));
        assert_eq!(fixed("book.part1.m4b").as_deref(), Some("book.part1.m4a"));
        assert_eq!(fixed("clip.mkv").as_deref(), Some("clip.mp4"));
        assert_eq!(fixed("ringtone.m4r").as_deref(), Some("ringtone.m4a"));
        for kept in ["photo.png", "logo.ai", "logo.eps", "drawing.svgz", "film.ogv"] {
            assert_eq!(fixed(kept), None);
        }
        assert_eq!(fixed("notes"), None);
        assert_eq!(fixed(".aac"), None);
    }
}
