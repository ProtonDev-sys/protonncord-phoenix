//! What a header decorator reads from the profiles of the authors it
//! decorates (`protoncord.profiles`' `get`): the last profile Phoenix
//! received for each, which it asks for when a profile is opened.
//!
//! A decorator asks [`Profiled::get`] for its author's value. Authors whose
//! profile had not come yet, and now and then all of them, are asked about
//! again by [`Profiled::recheck`], which a plugin calls from a timer and
//! answers by redrawing the author lines when a value changed.

use protoncord_phoenix_api::Profiles;
use serde_json::Value;
use std::{
    collections::HashMap,
    sync::{Mutex, PoisonError},
};

/// The most authors kept before starting again.
const MOST_AUTHORS: usize = 5000;
/// Every this many rechecks, authors whose profile had come are asked about
/// again too, for a change.
const KNOWN_EVERY: u32 = 6;

/// A value read from authors' profiles, by author.
pub struct Profiled<T> {
    read: fn(&Value) -> T,
    /// `None` while Phoenix has received no profile for the author.
    known: Mutex<HashMap<u64, Option<T>>>,
    rechecks: Mutex<u32>,
}

impl<T: Clone + PartialEq> Profiled<T> {
    /// Reads each profile with `read`, given the profile as Discord sent it.
    pub fn new(read: fn(&Value) -> T) -> Self {
        Self { read, known: Mutex::new(HashMap::new()), rechecks: Mutex::new(0) }
    }

    fn fetch(&self, profiles: &dyn Fn(u64) -> Option<String>, user: u64) -> Option<T> {
        let text = profiles(user)?;
        let profile: Value = serde_json::from_str(&text).ok()?;
        Some((self.read)(&profile))
    }

    /// The author's value, or `None` while Phoenix has received no profile
    /// for them.
    pub fn get(&self, profiles: Profiles, user: u64) -> Option<T> {
        self.get_with(&|user| profiles.get(user).ok(), user)
    }

    fn get_with(&self, profiles: &dyn Fn(u64) -> Option<String>, user: u64) -> Option<T> {
        if let Some(value) = self.known.lock().unwrap_or_else(PoisonError::into_inner).get(&user) {
            return value.clone();
        }
        let value = self.fetch(profiles, user);
        let mut known = self.known.lock().unwrap_or_else(PoisonError::into_inner);
        if known.len() >= MOST_AUTHORS {
            known.clear();
        }
        known.insert(user, value.clone());
        value
    }

    /// Asks again about the authors whose profile had not come, and every
    /// few calls about all of them. Whether any value changed.
    pub fn recheck(&self, profiles: Profiles) -> bool {
        self.recheck_with(&|user| profiles.get(user).ok())
    }

    fn recheck_with(&self, profiles: &dyn Fn(u64) -> Option<String>) -> bool {
        let all = {
            let mut rechecks = self.rechecks.lock().unwrap_or_else(PoisonError::into_inner);
            *rechecks = rechecks.wrapping_add(1);
            *rechecks % KNOWN_EVERY == 0
        };
        let users: Vec<u64> = self
            .known
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .filter(|(_, value)| all || value.is_none())
            .map(|(&user, _)| user)
            .collect();
        let mut changed = false;
        for user in users {
            let value = self.fetch(profiles, user);
            let mut known = self.known.lock().unwrap_or_else(PoisonError::into_inner);
            if known.get(&user) != Some(&value) {
                known.insert(user, value);
                changed = true;
            }
        }
        changed
    }

    /// Forgets every author, so each is asked about again.
    pub fn clear(&self) {
        self.known.lock().unwrap_or_else(PoisonError::into_inner).clear();
    }
}

/// The pronouns a profile shows: the server profile's, else the user's.
pub fn pronouns(profile: &Value) -> Option<String> {
    [&profile["guild_member_profile"]["pronouns"], &profile["user_profile"]["pronouns"]]
        .into_iter()
        .filter_map(Value::as_str)
        .map(str::trim)
        .find(|pronouns| !pronouns.is_empty())
        .map(str::to_owned)
}

/// A badge on a profile.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Badge {
    /// Discord's name for it, such as `premium` or `hypesquad_house_1`.
    pub id: String,
    /// What its tooltip says.
    pub description: String,
}

/// The badges a profile shows, in its order: the user's, then the server's.
pub fn badges(profile: &Value) -> Vec<Badge> {
    [&profile["badges"], &profile["guild_badges"]]
        .into_iter()
        .filter_map(Value::as_array)
        .flatten()
        .filter_map(|badge| {
            Some(Badge {
                id: badge["id"].as_str()?.to_owned(),
                description: badge["description"].as_str().unwrap_or_default().to_owned(),
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    #[test]
    fn values_are_kept_until_they_change() {
        let profiles = RefCell::new(HashMap::<u64, String>::new());
        let ask = |user: u64| profiles.borrow().get(&user).cloned();
        let seen = Profiled::new(pronouns);
        assert_eq!(seen.get_with(&ask, 1), None);
        profiles.borrow_mut().insert(1, r#"{"user_profile":{"pronouns":"she/her"}}"#.into());
        // Kept as missing until it is checked again.
        assert_eq!(seen.get_with(&ask, 1), None);
        assert!(seen.recheck_with(&ask));
        assert_eq!(seen.get_with(&ask, 1), Some(Some("she/her".into())));
        assert!(!seen.recheck_with(&ask));
        // A known author is asked about again every few rechecks.
        profiles.borrow_mut().insert(1, r#"{"user_profile":{"pronouns":"they/them"}}"#.into());
        let changed = (0..KNOWN_EVERY).map(|_| seen.recheck_with(&ask)).filter(|&changed| changed).count();
        assert_eq!(changed, 1);
        assert_eq!(seen.get_with(&ask, 1), Some(Some("they/them".into())));
    }

    #[test]
    fn reads_pronouns_and_badges() {
        let profile: Value = serde_json::from_str(
            r#"{"user_profile":{"pronouns":"  "},"guild_member_profile":{"pronouns":"he/him"},
                "badges":[{"id":"premium","description":"Subscriber since 1 Jan 2020"},{"description":"no id"}],
                "guild_badges":[{"id":"guild_booster_lvl1","description":"Server boosting"}]}"#,
        )
        .unwrap();
        assert_eq!(pronouns(&profile).as_deref(), Some("he/him"));
        let ids: Vec<String> = badges(&profile).into_iter().map(|badge| badge.id).collect();
        assert_eq!(ids, ["premium", "guild_booster_lvl1"]);
        assert_eq!(pronouns(&serde_json::json!({"user_profile": {"pronouns": ""}})), None);
    }
}
