//! Phoenix's performance metrics, which a plugin can stop through
//! `protoncord.requests` (`REQUESTS_NO_METRICS`): the two functions that
//! record a metric (a count and a distribution) return at once, so the
//! batches Phoenix sends to `/metrics/v2` stay empty. This is what
//! Vencord's NoTrack does to Discord's `increment` and `distribution`.
//!
//! Both live in Phoenix's `ops\monitoring.rs`, with the function they
//! record through and the one that flushes. Of the functions that load a
//! panic location in that file, the recorders are the two that call a
//! function there which itself calls another there (record, then flush).
//! Each stores the field name `name` while building the metric.

use crate::{code, sites::Site, tweaks::Tweak};
use protoncord_hook::{Image, Pattern};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{
        Mutex, PoisonError,
        atomic::{AtomicU8, AtomicUsize, Ordering},
    },
};

const SOURCE: &[u8] = b"ops\\monitoring.rs";
/// Where a path in a panic location starts.
const PATH_START: &[u8] = b"external/";
/// `mov dword ptr [reg], "name"`: the recorder writing a field name.
const NAME_FIELD: Pattern = Pattern::new("C7 ?? 6E 61 6D 65");

pub(crate) const TWEAK: Tweak = Tweak {
    title: "Performance metrics",
    sites: &["metrics_increment", "metrics_distribution"],
    find,
    check,
    install,
};

/// Whether metrics are recorded: 1 while any plugin asks for none.
static OFF: AtomicU8 = AtomicU8::new(0);
static OWNERS: Mutex<BTreeSet<u64>> = Mutex::new(BTreeSet::new());
static INCREMENT: AtomicUsize = AtomicUsize::new(0);
static DISTRIBUTION: AtomicUsize = AtomicUsize::new(0);

/// The functions that load a panic location in `ops\monitoring.rs`.
fn monitoring_functions(image: &Image) -> Vec<usize> {
    // The file's path, from where it starts: paths are stored one after
    // another, so the start is the last `external/` before the name.
    let mut starts = BTreeMap::new();
    for hit in image.find_data(SOURCE) {
        let window = hit.saturating_sub(512);
        let Some(before) = image.read(window, hit - window) else { continue };
        if let Some(at) = before.windows(PATH_START.len()).rposition(|bytes| bytes == PATH_START) {
            let start = window + at;
            starts.insert(start, hit + SOURCE.len() - start);
        }
    }
    let needles: Vec<[u8; 8]> = starts.keys().map(|start| start.to_le_bytes()).collect();
    let needles: Vec<&[u8]> = needles.iter().map(|bytes| &bytes[..]).collect();
    // A location is the path's pointer, then its length.
    let locations: Vec<usize> = image
        .find_data_all(&needles)
        .into_iter()
        .zip(starts.values())
        .flat_map(|(found, &length)| found.into_iter().filter(move |&at| image.read_usize(at + 8) == Some(length)))
        .collect();
    let mut functions: Vec<usize> = image
        .lea_references(&locations)
        .into_iter()
        .filter_map(|(_, site)| image.function(site).map(|(start, _)| start))
        .collect();
    functions.sort_unstable();
    functions.dedup();
    functions
}

fn find(image: &Image) -> Vec<Site> {
    let functions = monitoring_functions(image);
    let calls: BTreeMap<usize, Vec<usize>> = functions
        .iter()
        .map(|&function| {
            let targets = code::call_targets(image, function).unwrap_or_default();
            (function, targets.into_iter().filter(|target| functions.contains(target)).collect())
        })
        .collect();
    let recorders: Vec<usize> = functions
        .iter()
        .copied()
        .filter(|function| calls[function].iter().any(|callee| !calls[callee].is_empty()))
        .collect();
    match recorders[..] {
        [first, second] => {
            // The count has many callers, the distribution few.
            let callers = |function: usize| image.call_references(&[function]).len();
            let (increment, distribution) =
                if callers(first) >= callers(second) { (first, second) } else { (second, first) };
            vec![Ok(increment), Ok(distribution)]
        }
        _ => {
            let why = format!("found {} metric recorders in {} monitoring functions, not 2", recorders.len(), functions.len());
            vec![Err(why.clone()), Err(why)]
        }
    }
}

fn check(image: &Image, sites: &[usize]) -> Result<(), String> {
    for &site in sites {
        let (start, _) = image.function(site).ok_or("a metric recorder is missing")?;
        let code = image.function_code(site).ok_or("a metric recorder is unreadable")?;
        if start != site || NAME_FIELD.find_in(code).is_empty() {
            return Err("a metric recorder changed".into());
        }
    }
    Ok(())
}

unsafe fn install(image: &Image, sites: &[usize]) -> Result<(), String> {
    // SAFETY: the caller guarantees no thread runs either recorder; each
    // stub keeps every register and stack argument for the original.
    unsafe {
        let increment = protoncord_hook::hook(image, sites[0], increment_entry as *const () as usize)?;
        INCREMENT.store(increment, Ordering::Release);
        let distribution = protoncord_hook::hook(image, sites[1], distribution_entry as *const () as usize)?;
        DISTRIBUTION.store(distribution, Ordering::Release);
    }
    Ok(())
}

/// Returns at once while metrics are off; otherwise continues into the
/// original with its arguments untouched. Both recorders return nothing.
#[unsafe(naked)]
unsafe extern "C" fn increment_entry() {
    std::arch::naked_asm!(
        "cmp byte ptr [rip + {off}], 0",
        "jne 2f",
        "jmp qword ptr [rip + {original}]",
        "2:",
        "ret",
        off = sym OFF,
        original = sym INCREMENT,
    )
}

#[unsafe(naked)]
unsafe extern "C" fn distribution_entry() {
    std::arch::naked_asm!(
        "cmp byte ptr [rip + {off}], 0",
        "jne 2f",
        "jmp qword ptr [rip + {original}]",
        "2:",
        "ret",
        off = sym OFF,
        original = sym DISTRIBUTION,
    )
}

/// Sets whether one plugin generation wants metrics stopped.
pub(crate) fn set(owner: u64, off: bool) {
    let mut owners = OWNERS.lock().unwrap_or_else(PoisonError::into_inner);
    if off {
        owners.insert(owner);
    } else {
        owners.remove(&owner);
    }
    let now = u8::from(!owners.is_empty());
    if OFF.swap(now, Ordering::AcqRel) != now {
        let what = if now == 1 { "are no longer recorded, as a plugin asked" } else { "are recorded again" };
        crate::log("metrics", "INFO", &format!("performance metrics {what}"));
    }
}

pub(crate) fn revoke(owner: u64) {
    set(owner, false);
}
