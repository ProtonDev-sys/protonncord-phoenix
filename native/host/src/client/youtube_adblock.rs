//! `youtube-adblock`: YouTube embeds play without ads, as Vencord's
//! YoutubeAdblock does.
//!
//! Phoenix plays a YouTube or TikTok embed in a WebView2 view of its own:
//! a page it writes, holding the player's frame. Every such view is built
//! with a script of Phoenix's, which wraps `HTMLMediaElement.play` in
//! YouTube's and TikTok's documents to report failed plays. The view
//! builder takes it through `fn(out, builder, script: &str) -> out`, which
//! keeps the `&str` as a borrowed `Cow` in the builder's list of scripts
//! and moves the builder into `out`; WebView2 runs those scripts in every
//! document of the view, frames included, before the document's own.
//!
//! The tweak finds that function as the one called with Phoenix's script
//! (`lea r8, [script]; mov r9d, length; call`) at each of its uses, three
//! in 0.1.0.2208, four in 0.1.0.2498, and one since 2.0.102306, whose one
//! embed player also plays Twitch and SoundCloud. While a plugin asks, the detour
//! adds a script of the host's after Phoenix's: in a YouTube document it
//! takes the ads out of the player's data before the player reads it
//! (`adPlacements`, `adSlots`, `playerAds`), hides what is left of an ad's
//! interface, and skips an ad that plays anyway. It acts on nothing but
//! YouTube's documents, and sends nothing anywhere.

use super::ClientTweak;
use crate::{code, sites::Site, tweaks::Tweak};
use protoncord_hook::{Image, Pattern};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

/// How Phoenix's embed script starts: since 2.0.102306, and before.
const EMBED_SCRIPTS: [&[u8]; 2] = [
    b"(function () {\n  if (!/(^|\\.)(tiktok\\.com|youtube\\.com|",
    b"(function () {\n  if (!/(^|\\.)tiktok\\.com$/.test(location.hostname) &&",
];
/// `mov r8d, size; mov rcx, out; call memcpy`: how 2.0.101652 moves the
/// builder into `out`.
const MOVE_CALL: Pattern = Pattern::new("41 B8 ?? ?? 00 00 48 89 ?? E8");

pub(crate) const TWEAK: Tweak = Tweak {
    title: "YouTube ads",
    sites: &["youtube_adblock_view_script"],
    find,
    check,
    install,
};

pub(super) const CLIENT: ClientTweak = ClientTweak {
    name: protoncord_phoenix_api::TWEAK_YOUTUBE_ADBLOCK,
    feature: "client.youtube-adblock",
    permission: "discord:interface",
    tweak: &TWEAK,
    accepts: super::no_value,
    apply,
};

static ON: AtomicBool = AtomicBool::new(false);
static ORIGINAL: AtomicUsize = AtomicUsize::new(0);

fn apply(value: Option<&str>) {
    ON.store(value.is_some(), Ordering::Release);
}

/// The script the host adds. Its own code, run in each document of an
/// embed's view before the document's scripts.
const SCRIPT: &str = r#"
(function () {
  if (!/(^|\.)youtube(-nocookie)?\.com$/.test(location.hostname)) return;
  if (window.__protonncordYoutube) return;
  window.__protonncordYoutube = true;
  var keys = ['adPlacements', 'adSlots', 'playerAds', 'adBreakHeartbeatParams'];
  function clean(data) {
    if (!data || typeof data !== 'object') return data;
    for (var i = 0; i < keys.length; i++) if (keys[i] in data) delete data[keys[i]];
    if (data.playerResponse && typeof data.playerResponse === 'object') clean(data.playerResponse);
    return data;
  }
  var parse = JSON.parse;
  JSON.parse = function () { return clean(parse.apply(this, arguments)); };
  if (window.Response && Response.prototype.json) {
    var json = Response.prototype.json;
    Response.prototype.json = function () { return json.apply(this, arguments).then(clean); };
  }
  ['ytInitialPlayerResponse', 'playerResponse'].forEach(function (name) {
    var value = window[name];
    try {
      Object.defineProperty(window, name, {
        configurable: true,
        get: function () { return value; },
        set: function (next) { value = clean(next); }
      });
    } catch (_) {}
  });
  var css = '.video-ads,.ytp-ad-module,.ytp-ad-overlay-container,.ytp-ad-player-overlay,' +
    '.ytp-ad-image-overlay,.ytp-ad-text-overlay,.ytp-ad-preview-container{display:none!important}';
  function styled() {
    if (!document.documentElement || document.getElementById('protonncord-youtube')) return;
    var style = document.createElement('style');
    style.id = 'protonncord-youtube';
    style.textContent = css;
    document.documentElement.appendChild(style);
  }
  document.addEventListener('DOMContentLoaded', styled);
  styled();
  setInterval(function () {
    var player = document.querySelector('.ad-showing');
    if (!player) return;
    var video = player.querySelector('video');
    if (video && isFinite(video.duration)) video.currentTime = video.duration;
    var skip = document.querySelector('.ytp-ad-skip-button, .ytp-ad-skip-button-modern, .ytp-skip-ad-button');
    if (skip) skip.click();
  }, 300);
  PROBE
})();
"#;

/// What the script does under `PROTONCORD_PROBE_YOUTUBE`: say on the
/// player that it ran, for a test to read.
const PROBE: &str = r#"
  document.addEventListener('DOMContentLoaded', function () {
    var note = document.createElement('div');
    note.textContent = 'ProtonnCord YouTube script';
    note.style.cssText = 'position:fixed;left:0;top:0;right:0;z-index:2147483647;padding:12px;' +
      'background:#000;color:#fff;font:bold 28px sans-serif';
    document.body.appendChild(note);
  });
"#;

/// The script as added: with the probe's lines in tests, without them
/// otherwise. Kept for the life of the process, as the builder borrows it.
fn host_script() -> &'static str {
    static SCRIPTS: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    SCRIPTS.get_or_init(|| {
        let probe = std::env::var_os("PROTONCORD_PROBE_YOUTUBE").is_some();
        SCRIPT.replace("  PROBE\n", if probe { PROBE } else { "" })
    })
}

/// The view builder's script function: what each use of Phoenix's embed
/// script calls with it. All uses must agree.
fn adds_script(image: &Image) -> Result<usize, String> {
    const SHORTEST: usize = 200;
    let scripts = image.find_data_all(&EMBED_SCRIPTS).concat();
    if scripts.is_empty() {
        return Err("Phoenix's embed script is not in this build".into());
    }
    let mut targets = Vec::new();
    for (script, site) in image.lea_references(&scripts) {
        let (start, _) = image.function(site).ok_or("a use of the embed script is outside any function")?;
        let body = code::function(image, start).ok_or("a use of the embed script is unreadable")?;
        let call = code::calls(&body)
            .into_iter()
            .find(|call| call.at > site && call.args[2] == code::Value::Static(script))
            .ok_or("a use of the embed script passes it to no call")?;
        if !matches!(call.args[3], code::Value::Immediate(length) if length > SHORTEST as u64) {
            return Err("a use of the embed script does not pass its length".into());
        }
        targets.push(call.target);
    }
    targets.sort_unstable();
    targets.dedup();
    match targets[..] {
        [target] => Ok(target),
        [] => Err("nothing loads Phoenix's embed script".into()),
        _ => Err(format!("the embed script is passed to {} functions, not 1", targets.len())),
    }
}

fn find(image: &Image) -> Vec<Site> {
    vec![adds_script(image)]
}

/// The code at the cached site. The cache is of this very build, so the
/// function is not looked for again.
fn check(image: &Image, sites: &[usize]) -> Result<(), String> {
    // It keeps the script and moves the builder into `out`: `rep movsb`
    // until 2.0.101321, a `memcpy` of a fixed size since 2.0.101652.
    let code = image.function_code(sites[0]).ok_or("the view builder's script function is unreadable")?;
    let moves = code.windows(2).any(|bytes| bytes == [0xf3, 0xa4]) || !MOVE_CALL.find_in(code).is_empty();
    if code.len() > 0x100 || !moves {
        return Err("the view builder's script function changed".into());
    }
    Ok(())
}

unsafe fn install(image: &Image, sites: &[usize]) -> Result<(), String> {
    // SAFETY: the caller guarantees no thread runs the function; the
    // detour has its ABI.
    let original = unsafe { protoncord_hook::hook(image, sites[0], protoncord_hook::Detour::of(add as unsafe extern "C-unwind" fn(_, _, _, _) -> _))? };
    ORIGINAL.store(original, Ordering::Release);
    Ok(())
}

type AddFn = unsafe extern "C-unwind" fn(usize, usize, *const u8, usize) -> usize;

/// Whether a script is Phoenix's embed script.
unsafe fn is_embed_script(script: *const u8, length: usize) -> bool {
    EMBED_SCRIPTS.iter().any(|starts| {
        // SAFETY: Phoenix's `&str`, read no further than its length.
        length >= starts.len() && unsafe { std::slice::from_raw_parts(script, starts.len()) } == *starts
    })
}

/// Adds Phoenix's script, then the host's after its embed script.
unsafe extern "C-unwind" fn add(out: usize, builder: usize, script: *const u8, length: usize) -> usize {
    // SAFETY: installed before Phoenix ran.
    let original: AddFn = unsafe { std::mem::transmute(ORIGINAL.load(Ordering::Acquire)) };
    // SAFETY: Phoenix's own arguments.
    let result = unsafe { original(out, builder, script, length) };
    // SAFETY: as above.
    if ON.load(Ordering::Acquire) && !script.is_null() && unsafe { is_embed_script(script, length) } {
        let ours = host_script();
        // SAFETY: the builder is in `out` now; moving it onto itself keeps
        // it, and the script lives as long as the process.
        unsafe { original(out, out, ours.as_ptr(), ours.len()) };
        crate::log("client", "INFO", "youtube-adblock: added the ad blocker to an embed's player");
    }
    result
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_script_is_whole_and_has_no_probe_unless_asked() {
        let script = super::SCRIPT.replace("  PROBE\n", "");
        assert!(!script.contains("PROBE"));
        assert!(script.trim_start().starts_with("(function () {"));
        assert!(script.trim_end().ends_with("})();"));
        assert_eq!(script.matches('{').count(), script.matches('}').count());
        assert_eq!(script.matches('(').count(), script.matches(')').count());
        assert!(super::SCRIPT.contains("  PROBE\n"));
    }

    /// Runs the locator and check, offline, on the installed Phoenix and on
    /// the Windows x64 builds kept for offline checks. Skips what is not on
    /// this PC.
    #[test]
    fn finds_the_view_script_function_on_every_windows_build() {
        let installed = std::env::var_os("PROTONCORD_PHOENIX").map(std::path::PathBuf::from).or_else(|| {
            protoncord_hook::location::installed()
        });
        let builds = installed
            .filter(|path| path.is_file())
            .map(|path| ("installed".to_owned(), path))
            .into_iter()
            .chain(protoncord_hook::builds::all().into_iter().filter(|(target, _)| target == "win-x64"));
        for (target, path) in builds {
            let image = protoncord_hook::Image::open(&path, None).unwrap_or_else(|error| panic!("{target}: {error}"));
            let sites: Vec<usize> =
                super::find(&image).into_iter().collect::<Result<_, _>>().unwrap_or_else(|error| panic!("{target}: {error}"));
            eprintln!("{target}: {:x?}", sites.iter().map(|site| site - image.base()).collect::<Vec<_>>());
            super::check(&image, &sites).unwrap_or_else(|error| panic!("{target}: {error}"));
        }
    }
}
