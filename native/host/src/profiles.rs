//! `protoncord.profiles`: the profiles Phoenix receives, and how they are
//! shown.
//!
//! Phoenix reads a user's profile (`GET /users/{id}/profile`) with
//! serde_json. Its HTTP client hands the body to a small function,
//! `fn(out, text, length) -> out`, that checks the text is UTF-8 and reads
//! a `UserProfile` from it. Each plugin's hook is given that text, and what
//! the hooks answer is applied to it before Phoenix reads it, so every place
//! Phoenix shows the profile shows the change.
//!
//! The function is found from the struct's names, which serde's code loads
//! and which are stored one after another (`"UserProfile" "user"
//! "user_profile" "badges" ...`): from the functions loading the struct's
//! own name, and from those loading most of its fields' names. From either,
//! the function the host hooks is a few callers up: the deserializer, and
//! in newer builds a `serde_json::Value` the text is read into first.
//!
//! The account's own profile is never changed, so Phoenix's profile editor
//! starts from what the account really has.

use crate::{log, sites::Site, tweaks::Tweak};
use protoncord_hook::Image;
use serde::Deserialize;
use serde_json::{Map, Value};
use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    sync::{
        Mutex, OnceLock, PoisonError, RwLock,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
};

/// The struct's name and its first field, as serde stores them. In some
/// builds the name is stored elsewhere, and in 2.0.100863 only what prints
/// the struct for debugging loads it, which leads to no reader.
const NAME: &[u8] = b"UserProfileuser";
/// Fields stored one after another, in pairs from all over the struct. The
/// text of a field between two others is stored elsewhere when other code
/// has the same text, and that changes between builds, as the fields do: one
/// such change splits one pair at most.
const FIELDS: [&[u8]; 5] = [
    b"user_profilebadges",
    b"guild_badgesmutual_guilds",
    b"mutual_friends_countconnected_accounts",
    b"premium_sincepremium_guild_since",
    b"guild_memberguild_member_profile",
];
/// The fewest of [`FIELDS`] loaded by a function that reads or writes the
/// struct. In every build seen each of those loads all of them.
const FEWEST_FIELDS: usize = 3;
/// The most callers between a function loading those names and the one the
/// host hooks: 2 or 3 when the struct is read straight from the text, 4 when
/// it is read from a `serde_json::Value`.
const MOST_CALLERS: usize = 4;
/// The longest function that only checks the text and reads the profile.
const MOST_PARSE: usize = 0x100;
/// The longest profile text the hooks are given.
const MOST_TEXT: usize = 1 << 20;
/// Profiles kept for `get`, newest last, and the most text they may hold
/// together.
const MOST_KEPT: usize = 256;
const MOST_KEPT_TEXT: usize = 4 << 20;
/// Lines a plugin may add under the bio, and the length of each.
pub(crate) const MOST_LINES: usize = 8;
pub(crate) const MOST_LINE: usize = 300;
/// `premium_type` of a Nitro profile, the only kind Phoenix themes.
const NITRO: u64 = 2;
/// The longest answer a hook may give.
pub(crate) const MOST_ANSWER: usize = protoncord_phoenix_api::MAX_PROFILE_OUTPUT;

pub(crate) const TWEAK: Tweak = Tweak { title: "Profiles", sites: &["profile_parse"], find, check, install };

/// Given `(account, user, guild, json)`, a plugin's answer, if it has one.
pub(crate) type ProfileHook = Box<dyn Fn(u64, u64, u64, &str) -> Option<String> + Send + Sync>;

static HOOKS: RwLock<Vec<(u64, ProfileHook)>> = RwLock::new(Vec::new());
static ANY: AtomicBool = AtomicBool::new(false);
static PARSE: AtomicUsize = AtomicUsize::new(0);
/// The profiles Phoenix received, as Discord sent them, by user.
static KEPT: Mutex<VecDeque<(u64, String)>> = Mutex::new(VecDeque::new());
/// The plugin generations whose changes have been logged once.
static LOGGED: Mutex<BTreeSet<u64>> = Mutex::new(BTreeSet::new());

/// Sets, or with `None` removes, one plugin generation's hook. Hooks run in
/// the order they were first set.
pub(crate) fn set_hook(owner: u64, hook: Option<ProfileHook>) {
    let mut hooks = HOOKS.write().unwrap_or_else(PoisonError::into_inner);
    match (hooks.iter().position(|(id, _)| *id == owner), hook) {
        (Some(at), Some(hook)) => hooks[at].1 = hook,
        (None, Some(hook)) => hooks.push((owner, hook)),
        (Some(at), None) => drop(hooks.remove(at)),
        (None, None) => {}
    }
    ANY.store(!hooks.is_empty(), Ordering::Release);
}

pub(crate) fn revoke(owner: u64) {
    set_hook(owner, None);
}

/// Whether this Phoenix build has the place profiles are read.
pub(crate) fn available() -> Result<(), String> {
    crate::tweaks::status(TWEAK.title)
}

/// Whether each place is there, by feature name.
pub(crate) fn features() -> Vec<(&'static str, Result<(), String>)> {
    vec![("profiles.received", available())]
}

/// The last profile Phoenix received for `user`, as Discord sent it.
pub(crate) fn get(user: u64) -> Option<String> {
    let kept = KEPT.lock().unwrap_or_else(PoisonError::into_inner);
    kept.iter().rev().find(|(id, _)| *id == user).map(|(_, text)| text.clone())
}

fn keep(user: u64, text: &str) {
    let mut kept = KEPT.lock().unwrap_or_else(PoisonError::into_inner);
    kept.retain(|(id, _)| *id != user);
    let mut held: usize = kept.iter().map(|(_, text)| text.len()).sum();
    while kept.len() >= MOST_KEPT || (!kept.is_empty() && held + text.len() > MOST_KEPT_TEXT) {
        held -= kept.pop_front().map_or(0, |(_, text)| text.len());
    }
    kept.push_back((user, text.to_owned()));
}

// ---------------------------------------------------------------------------
// What a hook answers.

/// A hook's answer, read.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Answer {
    /// Lines of small text under the bio.
    pub(crate) lines: Vec<String>,
    /// `Some(None)` shows no theme; `Some(Some(colours))` shows these.
    pub(crate) theme: Option<Option<[u32; 2]>>,
}

#[derive(Deserialize)]
struct AnswerText {
    #[serde(default)]
    lines: Option<Vec<String>>,
    #[serde(default, deserialize_with = "present")]
    theme: Option<Option<[u32; 2]>>,
}

/// A key that is there, even as `null`, is `Some`.
fn present<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<Option<Option<[u32; 2]>>, D::Error> {
    Option::<[u32; 2]>::deserialize(deserializer).map(Some)
}

/// Reads an answer; keys the host does not know are ignored.
pub(crate) fn parse_answer(text: &str) -> Result<Answer, String> {
    if text.len() > MOST_ANSWER {
        return Err("the answer is too long".into());
    }
    if !text.trim_start().starts_with('{') {
        return Err("an answer is a JSON object".into());
    }
    let answer: AnswerText = serde_json::from_str(text).map_err(|error| error.to_string())?;
    let lines = answer.lines.unwrap_or_default();
    if lines.len() > MOST_LINES {
        return Err(format!("{} lines, more than {MOST_LINES}", lines.len()));
    }
    let lines: Vec<String> = lines
        .into_iter()
        .map(|line| line.split_whitespace().collect::<Vec<_>>().join(" "))
        .filter(|line| !line.is_empty())
        .collect();
    if lines.iter().any(|line| line.chars().count() > MOST_LINE) {
        return Err(format!("a line is longer than {MOST_LINE} characters"));
    }
    if let Some(Some(colours)) = answer.theme
        && colours.iter().any(|&colour| colour > 0xff_ffff)
    {
        return Err("a theme colour is not 0xRRGGBB".into());
    }
    Ok(Answer { lines, theme: answer.theme })
}

/// The user a profile is about, and the server it was asked for.
pub(crate) fn about(profile: &Value) -> Option<(u64, u64)> {
    let user = profile.get("user")?.get("id")?.as_str()?.parse().ok()?;
    let guild = profile
        .get("guild_member_profile")
        .and_then(|member| member.get("guild_id"))
        .and_then(Value::as_str)
        .and_then(|id| id.parse().ok())
        .unwrap_or(0);
    Some((user, guild))
}

/// Applies an answer to a profile.
pub(crate) fn apply(profile: &mut Value, answer: &Answer) {
    for key in ["user_profile", "guild_member_profile"] {
        let Some(Value::Object(part)) = profile.get_mut(key) else { continue };
        match answer.theme {
            None => {}
            Some(None) => {
                part.insert("theme_colors".into(), Value::Null);
            }
            // A server's own theme is left alone; the colours are the
            // user's.
            Some(Some(colours)) if key == "user_profile" => {
                part.insert("theme_colors".into(), Value::from(colours.to_vec()));
            }
            Some(Some(_)) => {}
        }
        add_lines(part, key == "user_profile", &answer.lines);
    }
    // Phoenix themes every Nitro profile, from its colours or, without
    // them, from its avatar, and no other: a profile given colours is shown
    // as a Nitro one, and one shown without a theme as one without Nitro.
    if let Some(theme) = answer.theme
        && let Some(profile) = profile.as_object_mut()
        && profile.get("user_profile").is_some_and(Value::is_object)
    {
        let kind = if theme.is_some() { NITRO } else { 0 };
        profile.insert("premium_type".into(), Value::from(kind));
    }
}

/// `PROTONCORD_PROBE_PROFILE`: a JSON object merged into every profile but
/// the account's before the hooks see it, so a check can give a profile what
/// it lacks, such as theme colours. `get` gives the merged profile, the
/// account's own too, which Phoenix itself reads as it came.
fn probe() -> Option<&'static Value> {
    static PROBE: OnceLock<Option<Value>> = OnceLock::new();
    PROBE
        .get_or_init(|| {
            let text = std::env::var("PROTONCORD_PROBE_PROFILE").ok()?;
            serde_json::from_str(&text).ok().filter(Value::is_object)
        })
        .as_ref()
}

/// Merges `from` into `into`: objects key by key, anything else replaced.
fn merge(into: &mut Value, from: &Value) {
    match (into, from) {
        (Value::Object(into), Value::Object(from)) => {
            for (key, value) in from {
                merge(into.entry(key.clone()).or_insert(Value::Null), value);
            }
        }
        (into, from) => *into = from.clone(),
    }
}

/// Puts `lines` under the bio, as small text. A server's bio, which Phoenix
/// shows in place of the user's, gets them only when it has one.
fn add_lines(part: &mut Map<String, Value>, always: bool, lines: &[String]) {
    if lines.is_empty() {
        return;
    }
    let bio = part.get("bio").and_then(Value::as_str).unwrap_or_default().trim_end().to_owned();
    if bio.is_empty() && !always {
        return;
    }
    let added: Vec<String> = lines.iter().map(|line| format!("-# {line}")).collect();
    let bio = if bio.is_empty() { added.join("\n") } else { format!("{bio}\n\n{}", added.join("\n")) };
    part.insert("bio".into(), Value::String(bio));
}

/// Runs the hooks on a profile's text; the text Phoenix should read
/// instead, if any hook changed it.
fn rewrite(text: &str) -> Option<String> {
    let mut profile: Value = serde_json::from_str(text).ok()?;
    let (user, guild) = about(&profile)?;
    let probe = probe();
    let account = crate::session::account().unwrap_or(0);
    // A probe stands in for what Discord sent, so `get` gives it too.
    let probed = match probe {
        Some(probe) if user != account => {
            merge(&mut profile, probe);
            serde_json::to_string(&profile).ok()
        }
        // Phoenix reads the account's own as it came, since the profile
        // editor starts from it; `get` gives it probed, so a check can give
        // the account's own author lines what plugins read from profiles.
        Some(probe) => {
            let mut own = profile.clone();
            merge(&mut own, probe);
            serde_json::to_string(&own).ok()
        }
        None => None,
    };
    keep(user, probed.as_deref().unwrap_or(text));
    if !ANY.load(Ordering::Acquire) && probe.is_none() {
        return None;
    }
    // The account's own profile is what the profile editor starts from.
    if user == account {
        return None;
    }
    let mut changed_by = Vec::new();
    for (owner, hook) in HOOKS.read().unwrap_or_else(PoisonError::into_inner).iter() {
        let current = serde_json::to_string(&profile).ok()?;
        let Some(answer) = hook(account, user, guild, &current) else { continue };
        match parse_answer(&answer) {
            Ok(answer) => {
                apply(&mut profile, &answer);
                changed_by.push(*owner);
            }
            Err(why) => log("profiles", "WARN", &format!("a plugin's answer about a profile cannot be used: {why}")),
        }
    }
    if changed_by.is_empty() && probe.is_none() {
        return None;
    }
    let mut logged = LOGGED.lock().unwrap_or_else(PoisonError::into_inner);
    for owner in changed_by {
        if logged.insert(owner) {
            log("profiles", "INFO", "a plugin changed how a profile is shown; later changes are not logged");
        }
    }
    serde_json::to_string(&profile).ok()
}

// ---------------------------------------------------------------------------
// The site.

type Parse = unsafe extern "C" fn(usize, *const u8, usize) -> usize;

unsafe extern "C" fn parse_detour(out: usize, text: *const u8, length: usize) -> usize {
    // SAFETY: installed only once PARSE holds the original.
    let original: Parse = unsafe { std::mem::transmute(PARSE.load(Ordering::Acquire)) };
    let changed = if text.is_null() || length > MOST_TEXT {
        None
    } else {
        // SAFETY: Phoenix's own body text, lent for this call.
        let bytes = unsafe { std::slice::from_raw_parts(text, length) };
        std::str::from_utf8(bytes).ok().and_then(|text| std::panic::catch_unwind(|| rewrite(text)).ok().flatten())
    };
    match changed {
        // SAFETY: Phoenix's own call, with text that lives until it returns;
        // the profile it reads owns copies of what it keeps.
        Some(changed) => unsafe { original(out, changed.as_ptr(), changed.len()) },
        // SAFETY: Phoenix's own call.
        None => unsafe { original(out, text, length) },
    }
}

fn starts_of(image: &Image, sites: impl IntoIterator<Item = usize>) -> BTreeSet<usize> {
    sites.into_iter().filter_map(|site| image.function(site)).map(|(start, _)| start).collect()
}

fn callers(image: &Image, target: usize) -> BTreeSet<usize> {
    starts_of(image, image.call_references(&[target]).into_iter().map(|(_, site)| site))
}

/// Whether `parse` is the small function that checks the text and then
/// reads the profile through `deserialize`, leaving the text's registers
/// to the check.
fn is_parse(image: &Image, parse: usize, deserialize: usize) -> bool {
    let Some((start, end)) = image.function(parse) else { return false };
    if start != parse || end - start > MOST_PARSE {
        return false;
    }
    let Some(body) = crate::code::function(image, parse) else { return false };
    // The check, the read, and in some builds turning a check's failure
    // into serde's error.
    let calls = crate::code::calls(&body);
    let (Some(check), true) = (calls.first(), (2..=3).contains(&calls.len())) else { return false };
    let Some(first) = body.iter().position(|instruction| instruction.ip() as usize == check.at) else { return false };
    check.target != deserialize
        && calls[1].target == deserialize
        && [iced_x86::Register::RDX, iced_x86::Register::R8]
            .iter()
            .all(|&register| crate::code::last_write(&body, first, register).is_none())
}

/// The functions loading the struct's name.
fn naming(image: &Image) -> BTreeSet<usize> {
    let names = image.find_data(NAME);
    starts_of(image, image.lea_references(&names).into_iter().map(|(_, site)| site))
}

/// The functions loading at least [`FEWEST_FIELDS`] of [`FIELDS`].
fn naming_fields(image: &Image) -> BTreeSet<usize> {
    let mut loaded: BTreeMap<usize, usize> = BTreeMap::new();
    for fields in image.find_data_all(&FIELDS) {
        for function in starts_of(image, image.lea_references(&fields).into_iter().map(|(_, site)| site)) {
            *loaded.entry(function).or_default() += 1;
        }
    }
    loaded.into_iter().filter(|&(_, count)| count >= FEWEST_FIELDS).map(|(function, _)| function).collect()
}

/// The callers of `layer`, and theirs, that read a profile's text, each with
/// the function it reads the profile through.
fn readers(image: &Image, mut layer: BTreeSet<usize>) -> BTreeSet<(usize, usize)> {
    let mut found = BTreeSet::new();
    let mut seen = layer.clone();
    for _ in 0..MOST_CALLERS {
        let mut next = BTreeSet::new();
        for target in layer {
            for caller in callers(image, target) {
                if is_parse(image, caller, target) {
                    found.insert((caller, target));
                }
                if seen.insert(caller) {
                    next.insert(caller);
                }
            }
        }
        layer = next;
    }
    found
}

fn find_parse(image: &Image) -> Result<(usize, usize), String> {
    let (named, fielded) = (naming(image), naming_fields(image));
    if named.is_empty() && fielded.is_empty() {
        return Err("no function names UserProfile or its fields".into());
    }
    // Either will do, and where both lead to a reader it is to the same one.
    let found = [named, fielded]
        .into_iter()
        .map(|layer| readers(image, layer))
        .filter(|found| !found.is_empty())
        .reduce(|named, fielded| &named & &fielded)
        .unwrap_or_default();
    match found.into_iter().collect::<Vec<_>>()[..] {
        [one] => Ok(one),
        ref many => Err(format!("found {} profile readers, not 1", many.len())),
    }
}

/// The text [`find`] looks for, for the one pass over the data that finds
/// every feature's.
pub(crate) fn needles() -> impl Iterator<Item = &'static [u8]> {
    [NAME].into_iter().chain(FIELDS)
}

fn find(image: &Image) -> Vec<Site> {
    vec![find_parse(image).map(|(parse, _)| parse)]
}

fn check(image: &Image, sites: &[usize]) -> Result<(), String> {
    let [parse] = sites[..] else { return Err("profiles have 1 site".into()) };
    let deserialize = crate::code::call_targets(image, parse)
        .and_then(|targets| targets.get(1).copied())
        .ok_or("the function reading a profile's text is unreadable")?;
    if is_parse(image, parse, deserialize) {
        Ok(())
    } else {
        Err("the function reading a profile's text changed".into())
    }
}

unsafe fn install(image: &Image, sites: &[usize]) -> Result<(), String> {
    // SAFETY: the caller guarantees no thread runs the function; the detour
    // has its signature and passes every argument on.
    let original = unsafe { protoncord_hook::hook(image, sites[0], protoncord_hook::detour!(parse_detour, 3))? };
    PARSE.store(original, Ordering::Release);
    Ok(())
}

/// What is kept per user, for tests.
#[cfg(test)]
fn kept_users() -> std::collections::BTreeMap<u64, usize> {
    KEPT.lock().unwrap_or_else(PoisonError::into_inner).iter().map(|(user, text)| (*user, text.len())).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const PROFILE: &str = r##"{"user":{"id":"111","username":"someone"},"user_profile":{"bio":"Hello there","theme_colors":[1,2],"accent_color":null},"guild_member_profile":{"guild_id":"222","bio":"","theme_colors":[3,4]},"connected_accounts":[]}"##;

    #[test]
    fn reads_who_a_profile_is_about() {
        let profile: Value = serde_json::from_str(PROFILE).unwrap();
        assert_eq!(about(&profile), Some((111, 222)));
        let plain: Value = serde_json::from_str(r#"{"user":{"id":"5"}}"#).unwrap();
        assert_eq!(about(&plain), Some((5, 0)));
        assert_eq!(about(&serde_json::json!({"user": {}})), None);
    }

    #[test]
    fn answers_are_read_strictly_and_unknown_keys_ignored() {
        assert_eq!(parse_answer("{}").unwrap(), Answer::default());
        assert_eq!(parse_answer(r#"{"theme": null}"#).unwrap().theme, Some(None));
        assert_eq!(parse_answer(r#"{"theme": [16711680, 255], "later": 1}"#).unwrap().theme, Some(Some([0xff0000, 0xff])));
        assert_eq!(parse_answer(r#"{"lines": ["a\nb", "  "]}"#).unwrap().lines, ["a b"]);
        assert!(parse_answer(r#"{"theme": [16777216, 0]}"#).is_err());
        assert!(parse_answer(r#"{"lines": ["1","2","3","4","5","6","7","8","9"]}"#).is_err());
        assert!(parse_answer(&format!(r#"{{"lines": ["{}"]}}"#, "x".repeat(MOST_LINE + 1))).is_err());
        assert!(parse_answer("[]").is_err());
    }

    #[test]
    fn no_theme_clears_both_themes() {
        let mut profile: Value = serde_json::from_str(PROFILE).unwrap();
        apply(&mut profile, &Answer { theme: Some(None), ..Answer::default() });
        assert_eq!(profile["user_profile"]["theme_colors"], Value::Null);
        assert_eq!(profile["guild_member_profile"]["theme_colors"], Value::Null);
        assert_eq!(profile["user_profile"]["bio"], "Hello there");
        // Phoenix themes a Nitro profile without colours from its avatar.
        assert_eq!(profile["premium_type"], 0);
    }

    #[test]
    fn colours_go_on_the_users_profile_only() {
        let mut profile: Value = serde_json::from_str(PROFILE).unwrap();
        apply(&mut profile, &Answer { theme: Some(Some([0x123456, 0x654321])), ..Answer::default() });
        assert_eq!(profile["user_profile"]["theme_colors"], serde_json::json!([0x123456, 0x654321]));
        assert_eq!(profile["guild_member_profile"]["theme_colors"], serde_json::json!([3, 4]));
        // Phoenix draws theme colours only on a Nitro profile.
        assert_eq!(profile["premium_type"], NITRO);
    }

    #[test]
    fn lines_alone_leave_the_profile_kind() {
        let mut profile: Value = serde_json::from_str(PROFILE).unwrap();
        apply(&mut profile, &Answer { lines: vec!["one".into()], theme: None });
        assert_eq!(profile.get("premium_type"), None);
    }

    #[test]
    fn a_probe_merges_into_the_profile() {
        let mut profile: Value = serde_json::from_str(PROFILE).unwrap();
        merge(&mut profile, &serde_json::json!({"premium_type": 2, "user_profile": {"theme_colors": [1, 2]}}));
        assert_eq!(profile["premium_type"], 2);
        assert_eq!(profile["user_profile"]["theme_colors"], serde_json::json!([1, 2]));
        assert_eq!(profile["user_profile"]["bio"], "Hello there");
    }

    #[test]
    fn lines_go_under_the_bio_as_small_text() {
        let mut profile: Value = serde_json::from_str(PROFILE).unwrap();
        apply(&mut profile, &Answer { lines: vec!["one".into(), "two".into()], theme: None });
        assert_eq!(profile["user_profile"]["bio"], "Hello there\n\n-# one\n-# two");
        // The server's bio is empty, so Phoenix shows the user's.
        assert_eq!(profile["guild_member_profile"]["bio"], "");
        let mut empty = serde_json::json!({"user": {"id": "1"}, "user_profile": {"bio": null}});
        apply(&mut empty, &Answer { lines: vec!["only".into()], theme: None });
        assert_eq!(empty["user_profile"]["bio"], "-# only");
    }

    #[test]
    fn profiles_are_kept_by_user_newest_only() {
        keep(7, "{\"a\":1}");
        keep(7, "{\"a\":22}");
        assert_eq!(get(7).as_deref(), Some("{\"a\":22}"));
        assert_eq!(kept_users().get(&7), Some(&8));
        assert_eq!(get(8), None);
    }

    /// The fields' names lead to the reader in every build, and the
    /// struct's name to the same one or to none, so a later build can lose
    /// either.
    #[test]
    fn the_name_and_the_fields_lead_to_the_same_profile_reader() {
        let mut builds = protoncord_hook::builds::windows_history();
        builds.extend(std::env::var_os("PROTONCORD_PHOENIX").map(|path| ("candidate".to_owned(), path.into())));
        for (build, path) in builds {
            let image = Image::open(&path, None).unwrap_or_else(|error| panic!("{build}: {error}"));
            let _calls = image.index_search(&[], &needles().collect::<Vec<_>>());
            let one = find_parse(&image).unwrap_or_else(|why| panic!("{build}: {why}"));
            check(&image, &[one.0]).unwrap_or_else(|why| panic!("{build}: {why}"));
            let (named, fielded) = (naming(&image), naming_fields(&image));
            eprintln!(
                "{build}: reads profiles at {:#x}; {} functions load the name, {} the fields",
                one.0 - image.base(),
                named.len(),
                fielded.len()
            );
            let one = BTreeSet::from([one]);
            assert_eq!(readers(&image, fielded), one, "{build}: from the fields");
            let named = readers(&image, named);
            assert!(named.is_empty() || named == one, "{build}: from the name");
        }
    }
}
