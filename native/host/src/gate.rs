//! Removes Phoenix's account access gate, the "This app isn't available to
//! you" screen.
//!
//! Phoenix asks one selector whether this account may use the client. It
//! returns 0 or 1 once experiments resolve, or 2 while access is unknown.
//! Making it return 1 lets every account in. It runs long after startup, so
//! patching it from the host's early load is in time.

use protoncord_hook::{Image, Pattern};

// push rsi; sub rsp, 32; mov rsi, rcx; call experiments; mov ecx, eax;
// mov al, 2; test cl, cl; je done; mov rcx, rsi; call access; cmp al, 1;
// sete al; done: add rsp, 32; pop rsi; ret
pub(crate) const SELECTOR: Pattern = Pattern::new(
    "56 48 83 EC 20 48 89 CE E8 ?? ?? ?? ?? 89 C1 B0 02 84 C9 74 0D 48 89 F1 E8 ?? ?? ?? ?? 3C 01 0F 94 C0 48 83 C4 20 5E C3",
);
/// mov al, 1; ret
const ALLOW: [u8; 3] = [0xb0, 0x01, 0xc3];

pub(crate) fn find(image: &Image) -> Result<usize, String> {
    match image.scan(SELECTOR)[..] {
        [site] => Ok(site),
        [] => Err("this Phoenix build has no known account access gate".into()),
        _ => Err("the account access gate signature is ambiguous".into()),
    }
}

/// Checks that `site` is still the selector.
pub(crate) fn check(image: &Image, site: usize) -> Result<usize, String> {
    let entry = image.function(site).map(|(start, _)| start);
    if entry != Some(site)
        || !image
            .read(site, SELECTOR.span())
            .is_some_and(|code| SELECTOR.matches(code))
    {
        return Err("the account access gate changed".into());
    }
    Ok(site)
}

/// Makes the checked selector allow access.
///
/// # Safety
/// `site` must come from [`check`], and no thread may run the selector
/// during the write.
pub(crate) unsafe fn remove(image: &Image, site: usize) -> Result<(), String> {
    // SAFETY: forwarded from the caller.
    unsafe { image.patch(site, &ALLOW) }
}
