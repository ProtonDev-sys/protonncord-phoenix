//! The account's friend invites, as `Actions::friend_invites` lists them.

use crate::member_list::iso_millis;
use serde_json::Value;
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Invite {
    pub code: String,
    /// When it expires and how often it was used, in words.
    pub about: String,
}

impl Invite {
    /// What anyone can add the account with.
    pub fn link(&self) -> String {
        format!("https://discord.gg/{}", self.code)
    }
}

/// A code is letters and digits.
pub fn is_code(code: &str) -> bool {
    (1..=32).contains(&code.len()) && code.bytes().all(|byte| byte.is_ascii_alphanumeric())
}

/// Seconds since 1970.
pub fn now() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |time| time.as_secs() as i64)
}

/// How long until `time`, in words.
fn expires(time: &Value, now: i64) -> String {
    let Some(at) = time.as_str().and_then(iso_millis) else { return "Never expires".into() };
    let left = at / 1000 - now;
    let count = |count: i64, unit: &str| format!("Expires in {count} {unit}{}", if count == 1 { "" } else { "s" });
    match left {
        ..=0 => "Expired".into(),
        1..3600 => count((left + 59) / 60, "minute"),
        3600..86_400 => count((left + 1800) / 3600, "hour"),
        _ => count((left + 43_200) / 86_400, "day"),
    }
}

/// One invite, as Discord writes it.
pub fn invite(invite: &Value, now: i64) -> Option<Invite> {
    let code = invite["code"].as_str().filter(|code| is_code(code))?;
    let used = match (invite["uses"].as_u64().unwrap_or(0), invite["max_uses"].as_u64().unwrap_or(0)) {
        (0, _) => "not used yet".to_owned(),
        (1, 0) => "used once".to_owned(),
        (uses, 0) => format!("used {uses} times"),
        (uses, most) => format!("used {uses} of {most} times"),
    };
    Some(Invite { code: code.to_owned(), about: format!("{} · {used}", expires(&invite["expires_at"], now)) })
}

/// The invites in Discord's answer, or `None` for what is no list.
pub fn list(answer: &str, now: i64) -> Option<Vec<Invite>> {
    let invites: Value = serde_json::from_str(answer).ok()?;
    Some(invites.as_array()?.iter().filter_map(|one| invite(one, now)).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: i64 = 1_765_000_000;

    #[test]
    fn invites_say_when_they_expire_and_how_often_they_were_used() {
        let answer = r#"[{"code":"abc123","uses":1,"max_uses":5,"expires_at":"2025-12-12T05:46:40+00:00"},
            {"code":"forever","uses":0,"max_uses":0,"expires_at":null}, {"code":"../bad","uses":0}, {"uses":1}]"#;
        let found = list(answer, NOW).unwrap();
        assert_eq!(found.len(), 2);
        assert_eq!(found[0].about, "Expires in 6 days · used 1 of 5 times");
        assert_eq!(found[0].link(), "https://discord.gg/abc123");
        assert_eq!(found[1].about, "Never expires · not used yet");
        assert_eq!(list("[]", NOW), Some(Vec::new()));
        assert_eq!(list("{}", NOW), None);
    }

    #[test]
    fn times_left_are_written_short() {
        let left = |seconds: i64| expires(&"2025-12-06T05:46:40+00:00".into(), 1_765_000_000 - seconds);
        assert_eq!(left(0), "Expired");
        assert_eq!(left(30), "Expires in 1 minute");
        assert_eq!(left(90 * 60), "Expires in 2 hours");
        assert_eq!(left(86_400), "Expires in 1 day");
    }
}
