//! The reader's windows. The host shows them: a plugin has no desktop of its
//! own. Its text is never a shell command, HTML, a hyperlink handler or a
//! control word there, and its picture is decoded only within bounds.
use super::Result;
use protoncord_phoenix_api::{Desktop, Dialog, DialogOutcome, INVALID_ARGUMENT, UNSUPPORTED};
use zeroize::Zeroizing;

const FAILED: &str = "The local viewer could not open";
/// The host could not show the picture; the page still opens without it.
pub(super) const NO_PICTURE: &str = "The picture could not be shown";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Outcome {
    Invalidated,
    Closed,
    Button(u16),
}

/// Which of `buttons`, each an ID and its label, the host says was pressed.
fn outcome(pressed: DialogOutcome, buttons: &[(u16, &str)]) -> Result<Outcome> {
    match pressed {
        DialogOutcome::Closed => Ok(Outcome::Closed),
        DialogOutcome::Invalidated => Ok(Outcome::Invalidated),
        DialogOutcome::Button(index) => {
            buttons.get(index).map(|&(id, _)| Outcome::Button(id)).ok_or(FAILED)
        }
    }
}

pub(super) fn page(
    desktop: Desktop,
    title: &str,
    body: &str,
    buttons: &[(u16, &str)],
    active: &dyn Fn() -> bool,
    markdown: bool,
) -> Result<Outcome> {
    render(desktop, title, body, buttons, active, markdown, None)
}

pub(super) fn file_page(
    desktop: Desktop,
    title: &str,
    body: &str,
    buttons: &[(u16, &str)],
    active: &dyn Fn() -> bool,
    image: Option<&[u8]>,
) -> Result<Outcome> {
    render(desktop, title, body, buttons, active, false, image)
}

fn render(
    desktop: Desktop,
    title: &str,
    body: &str,
    buttons: &[(u16, &str)],
    active: &dyn Fn() -> bool,
    markdown: bool,
    image: Option<&[u8]>,
) -> Result<Outcome> {
    let labels: Vec<&str> = buttons.iter().map(|&(_, label)| label).collect();
    let dialog = Dialog { title, body, markdown, buttons: &labels, image, active: Some(active) };
    match desktop.show(&dialog) {
        Ok(pressed) => outcome(pressed, buttons),
        Err(UNSUPPORTED) if image.is_some() => Err(NO_PICTURE),
        Err(_) => Err(FAILED),
    }
}

pub(super) fn input(
    desktop: Desktop,
    title: &str,
    label: &str,
    active: &dyn Fn() -> bool,
) -> Result<Option<Zeroizing<String>>> {
    let answer = desktop.ask(title, label, Some(active)).map_err(|_| FAILED)?.map(Zeroizing::new);
    Ok(answer.filter(|_| active()))
}

/// The name a copy is saved under: the file's own, or a plain one when the
/// host will not save under that.
fn fallback(name: &str) -> String {
    let stem: String = name
        .rsplit_once('.')
        .map_or(name, |(stem, _)| stem)
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | ' '))
        .take(64)
        .collect();
    let stem = stem.trim();
    format!("{}.bin", if stem.is_empty() { "decrypted" } else { stem })
}

/// Lets the user choose where a decrypted copy goes. The host writes it,
/// under a name that cannot run, marked as coming from elsewhere.
pub(super) fn save(desktop: Desktop, name: &str, bytes: &[u8], active: &dyn Fn() -> bool) -> Result<()> {
    if !active() {
        return Err("File request closed");
    }
    let saved = match desktop.save_file(name, bytes) {
        Err(INVALID_ARGUMENT) => desktop.save_file(&fallback(name), bytes),
        saved => saved,
    };
    saved.map(|_| ()).map_err(|_| "Cannot save the local copy")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_press_is_one_of_the_buttons_shown_or_nothing() {
        let buttons = [(11, "Older"), (12, "Open files")];
        assert_eq!(outcome(DialogOutcome::Closed, &buttons), Ok(Outcome::Closed));
        assert_eq!(outcome(DialogOutcome::Invalidated, &buttons), Ok(Outcome::Invalidated));
        assert_eq!(outcome(DialogOutcome::Button(1), &buttons), Ok(Outcome::Button(12)));
        assert!(outcome(DialogOutcome::Button(2), &buttons).is_err());
    }

    #[test]
    fn a_refused_name_falls_back_to_a_plain_one() {
        assert_eq!(fallback("setup.exe"), "setup.bin");
        assert_eq!(fallback("..\\x:y.cmd"), "xy.bin");
        assert_eq!(fallback("???.scr"), "decrypted.bin");
        assert_eq!(fallback("noextension"), "noextension.bin");
    }
}
