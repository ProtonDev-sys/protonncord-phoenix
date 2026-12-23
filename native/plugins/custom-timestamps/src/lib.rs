//! CustomTimestamps: Vencord's plugin of the same name for Phoenix. The
//! time on a message's author line is written in a format you choose.

use protoncord_phoenix_api::{
    Host, PcStr, Plugin, Status, export_plugin,
    options::{Opt, Options},
};
use protonncord_plugin_kit::{
    header::{Decoration, Moment, headed},
    saved::{Saved, take_over},
};
use std::{ffi::c_void, sync::Arc};

/// The formats to pick from: each as it writes one evening, and how it is
/// written.
const STYLES: &[(&str, &str)] = &[
    ("2026-12-23 18:30:45", USUAL_FORMAT),
    ("23/12/2026 18:30", "DD/MM/YYYY HH:mm"),
    ("12/23/2026 6:30 PM", "MM/DD/YYYY h:mm A"),
    ("23 Dec 2026, 18:30", "D MMM YYYY, HH:mm"),
    ("Wed 23 Dec, 18:30", "ddd D MMM, HH:mm"),
    ("18:30:45", "HH:mm:ss"),
    ("18:30", "HH:mm"),
    ("6:30 PM", "h:mm A"),
];
const USUAL_FORMAT: &str = "YYYY-MM-DD HH:mm:ss";
const OWN: &str = "My own format";

const NAMES: [&str; STYLES.len() + 1] = {
    let mut names = [OWN; STYLES.len() + 1];
    let mut at = 0;
    while at < STYLES.len() {
        names[at] = STYLES[at].0;
        at += 1;
    }
    names
};

const OPTIONS: &[Opt] = &[
    Opt::choice("style", "Message times", "", &NAMES, STYLES[0].0),
    Opt::only("style", OWN),
    // Until one is typed, times are left as Discord writes them.
    Opt::field("format", "Format", "ddd D MMM YYYY, h:mm:ss A", ""),
];

/// The style in place of what was only a format to type.
fn style_before(saved: &Saved) -> Vec<(&'static str, String)> {
    let Some(format) = saved.text("format").filter(|format| *format != USUAL_FORMAT) else { return Vec::new() };
    let style = STYLES.iter().find(|(_, known)| *known == format).map_or(OWN, |(name, _)| name);
    vec![("style", style.to_owned())]
}

/// The format times are written in.
fn chosen_format(options: &Options) -> String {
    let style = options.text("style");
    match STYLES.iter().find(|(name, _)| *name == style) {
        Some((_, format)) => (*format).to_owned(),
        None => options.text("format"),
    }
}

const MONTHS: [&str; 12] =
    ["January", "February", "March", "April", "May", "June", "July", "August", "September", "October", "November", "December"];
const DAYS: [&str; 7] = ["Sunday", "Monday", "Tuesday", "Wednesday", "Thursday", "Friday", "Saturday"];

/// The tokens a format may hold, longest first.
const TOKENS: [&str; 22] = [
    "YYYY", "MMMM", "dddd", "SSS", "MMM", "ddd", "YY", "MM", "DD", "Do", "HH", "hh", "mm", "ss", "M", "D", "H", "h", "m",
    "s", "A", "a",
];

/// `moment` written as `format` says.
fn format(moment: &Moment, format: &str) -> String {
    use std::fmt::Write;
    let hour12 = match moment.hour % 12 {
        0 => 12,
        hour => hour,
    };
    let mut out = String::with_capacity(format.len());
    let mut rest = format;
    while let Some(first) = rest.chars().next() {
        if first == '[' {
            let end = rest.find(']').unwrap_or(rest.len());
            out.push_str(&rest[1..end]);
            rest = rest.get(end + 1..).unwrap_or("");
            continue;
        }
        let Some(token) = TOKENS.iter().find(|token| rest.starts_with(**token)) else {
            out.push(first);
            rest = &rest[first.len_utf8()..];
            continue;
        };
        let month = (moment.month as usize).clamp(1, 12) - 1;
        let day = moment.weekday as usize % 7;
        match *token {
            "YYYY" => write!(&mut out, "{:04}", moment.year).unwrap(),
            "YY" => write!(&mut out, "{:02}", moment.year.rem_euclid(100)).unwrap(),
            "MMMM" => out.push_str(MONTHS[month]),
            "MMM" => out.push_str(&MONTHS[month][..3]),
            "MM" => write!(&mut out, "{:02}", moment.month).unwrap(),
            "M" => write!(&mut out, "{}", moment.month).unwrap(),
            "DD" => write!(&mut out, "{:02}", moment.day).unwrap(),
            "D" => write!(&mut out, "{}", moment.day).unwrap(),
            "Do" => write!(&mut out, "{}{}", moment.day, suffix(moment.day)).unwrap(),
            "dddd" => out.push_str(DAYS[day]),
            "ddd" => out.push_str(&DAYS[day][..3]),
            "HH" => write!(&mut out, "{:02}", moment.hour).unwrap(),
            "H" => write!(&mut out, "{}", moment.hour).unwrap(),
            "hh" => write!(&mut out, "{hour12:02}").unwrap(),
            "h" => write!(&mut out, "{}", hour12).unwrap(),
            "mm" => write!(&mut out, "{:02}", moment.minute).unwrap(),
            "m" => write!(&mut out, "{}", moment.minute).unwrap(),
            "ss" => write!(&mut out, "{:02}", moment.second).unwrap(),
            "s" => write!(&mut out, "{}", moment.second).unwrap(),
            "SSS" => write!(&mut out, "{:03}", moment.millisecond).unwrap(),
            "A" => out.push_str(if moment.hour < 12 { "AM" } else { "PM" }),
            _ => out.push_str(if moment.hour < 12 { "am" } else { "pm" }),
        };
        rest = &rest[token.len()..];
    }
    out
}

fn suffix(day: u32) -> &'static str {
    match (day % 10, day % 100) {
        (_, 11..=13) => "th",
        (1, _) => "st",
        (2, _) => "nd",
        (3, _) => "rd",
        _ => "th",
    }
}

#[cfg(test)]
fn ordinal(day: u32) -> String {
    format!("{day}{}", suffix(day))
}

struct CustomTimestamps {
    host: Host,
    options: Arc<Options>,
}

impl Plugin for CustomTimestamps {
    fn new(host: Host) -> Result<Self, Status> {
        take_over(host, "style", &["format"], style_before);
        Ok(Self { host, options: Arc::new(Options::load(host, OPTIONS)?) })
    }

    fn start(&mut self) -> Result<(), Status> {
        self.options.publish("CustomTimestamps", "Writes message times in a format you choose.")?;
        // SAFETY: the plugin instance outlives the registration; the host
        // drains events before dropping it.
        unsafe { self.options.settings().set_handler(Some(on_event), (self as *mut Self).cast())? };
        let options = Arc::clone(&self.options);
        self.host.header()?.set(move |line| {
            let line = headed(line.json)?;
            let pattern = chosen_format(&options);
            if pattern.trim().is_empty() {
                return None;
            }
            let moment = Moment::at(line.message.timestamp, line.utc_offset);
            Decoration::time(format(&moment, &pattern)).answer()
        })?;
        Ok(())
    }
}

unsafe extern "C" fn on_event(user: *mut c_void, id: PcStr, _channel: u64, value: u8) {
    let _ = std::panic::catch_unwind(|| {
        // SAFETY: the user pointer is the plugin instance.
        let plugin = unsafe { &*user.cast::<CustomTimestamps>() };
        if let Ok(id) = unsafe { id.as_str() }
            && plugin.options.handle(id, value) == Ok(true)
            && let Ok(header) = plugin.host.header()
        {
            let _ = header.refresh();
        }
    });
}

export_plugin! {
    type: CustomTimestamps,
    id: "protonncord.custom-timestamps",
    name: "CustomTimestamps",
    version: "0.1.0",
    capabilities: ["header", "settings", "storage"]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_are_written_out() {
        // 2024-10-27 03:33:20.000 UTC, a Sunday.
        let moment = Moment::at(1_730_000_000_000, 0);
        assert_eq!(format(&moment, "YYYY-MM-DD HH:mm:ss"), "2024-10-27 03:33:20");
        assert_eq!(format(&moment, "ddd D MMM YY, h:mm A"), "Sun 27 Oct 24, 3:33 AM");
        assert_eq!(format(&moment, "dddd Do MMMM [at] HH:mm"), "Sunday 27th October at 03:33");
        assert_eq!(format(&Moment::at(1_730_000_000_000, 600), "hh:mm a"), "01:33 pm");
        assert_eq!(format(&moment, "[unclosed"), "unclosed");
    }

    #[test]
    fn each_style_is_named_as_it_writes() {
        // 2026-12-23 18:30:45 UTC.
        let moment = Moment::at(1_798_050_645_000, 0);
        for (name, pattern) in STYLES {
            assert_eq!(format(&moment, pattern), *name);
        }
        assert_eq!(NAMES.last(), Some(&OWN));
    }

    #[test]
    fn a_format_typed_before_is_kept() {
        let style = |format: &str| style_before(&Saved::of(&[("format", format.as_bytes())])).pop().map(|(_, style)| style);
        assert_eq!(style(USUAL_FORMAT), None);
        assert_eq!(style("HH:mm").as_deref(), Some("18:30"));
        assert_eq!(style("YYYY/MM/DD HH:mm:ss").as_deref(), Some(OWN));
    }

    #[test]
    fn ordinals() {
        assert_eq!([1, 2, 3, 4, 11, 12, 13, 21, 22, 23, 31].map(ordinal).join(" "), "1st 2nd 3rd 4th 11th 12th 13th 21st 22nd 23rd 31st");
    }
}
