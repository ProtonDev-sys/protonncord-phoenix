//! What a header decorator reads from the profiles of the authors it
//! decorates (`protoncord.profiles`' `get`): the last profile Phoenix
//! received for each, which it asks for when a profile is opened.
//!
//! A decorator asks [`Profiled::get`] for its author's value. The authors
//! last seen are asked about again by [`Profiled::recheck`], which a plugin
//! calls from a timer and answers by redrawing the author lines when a
//! value changed: those whose profile had not come every time, the others
//! now and then. The rest are not, as nobody opens a profile off the screen.

use protoncord_phoenix_api::Profiles;
use serde_json::Value;
use std::{
    collections::VecDeque,
    sync::{Mutex, PoisonError},
};

/// The most authors kept; the one not seen for longest goes.
const MOST_AUTHORS: usize = 500;
/// How many of the last seen are asked about again: more than a screen has.
const RECENT: usize = 100;
/// Every this many rechecks, those whose profile had come are asked about
/// too, for a change: their whole profile is read for it.
const KNOWN_EVERY: u32 = 100;

/// A value read from authors' profiles, by author.
pub struct Profiled<T> {
    read: fn(&Value) -> T,
    /// The author last seen is the last. The value is `None` while Phoenix
    /// has received no profile for them.
    known: Mutex<VecDeque<(u64, Option<T>)>>,
    rechecks: Mutex<u32>,
}

impl<T: Clone + PartialEq> Profiled<T> {
    /// Reads each profile with `read`, given the profile as Discord sent it.
    pub fn new(read: fn(&Value) -> T) -> Self {
        Self { read, known: Mutex::new(VecDeque::new()), rechecks: Mutex::new(0) }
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
        {
            let mut known = self.known.lock().unwrap_or_else(PoisonError::into_inner);
            if let Some(at) = known.iter().rposition(|(own, _)| *own == user)
                && let Some(entry) = known.remove(at)
            {
                let value = entry.1.clone();
                known.push_back(entry);
                return value;
            }
        }
        let value = self.fetch(profiles, user);
        let mut known = self.known.lock().unwrap_or_else(PoisonError::into_inner);
        known.retain(|(own, _)| *own != user);
        if known.len() >= MOST_AUTHORS {
            known.pop_front();
        }
        known.push_back((user, value.clone()));
        value
    }

    /// Asks again about the authors last seen whose profile had not come,
    /// and now and then about the others of them. Whether any value changed.
    pub fn recheck(&self, profiles: Profiles) -> bool {
        self.recheck_with(&|user| profiles.get(user).ok())
    }

    fn recheck_with(&self, profiles: &dyn Fn(u64) -> Option<String>) -> bool {
        let all = {
            let mut rechecks = self.rechecks.lock().unwrap_or_else(PoisonError::into_inner);
            *rechecks = rechecks.wrapping_add(1);
            rechecks.is_multiple_of(KNOWN_EVERY)
        };
        let users: Vec<u64> = {
            let known = self.known.lock().unwrap_or_else(PoisonError::into_inner);
            known.iter().rev().take(RECENT).filter(|(_, value)| all || value.is_none()).map(|(user, _)| *user).collect()
        };
        let mut changed = false;
        for user in users {
            let value = self.fetch(profiles, user);
            // One Phoenix no longer keeps is as it was last read.
            if value.is_none() {
                continue;
            }
            let mut known = self.known.lock().unwrap_or_else(PoisonError::into_inner);
            if let Some((_, own)) = known.iter_mut().find(|(own, _)| *own == user)
                && *own != value
            {
                *own = value;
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
    use std::{cell::RefCell, collections::HashMap};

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
    fn only_the_authors_last_seen_are_asked_about_again() {
        let asked = RefCell::new(Vec::new());
        let ask = |user: u64| {
            asked.borrow_mut().push(user);
            None
        };
        let seen = Profiled::new(pronouns);
        for user in 1..=600 {
            seen.get_with(&ask, user);
        }
        assert_eq!(seen.known.lock().unwrap().len(), MOST_AUTHORS);
        // Somebody seen long ago writes again.
        seen.get_with(&ask, 300);
        asked.borrow_mut().clear();
        assert!(!seen.recheck_with(&ask));
        let asked = asked.into_inner();
        assert_eq!((asked.len(), asked[0], asked[1]), (RECENT, 300, 600));
    }

    #[test]
    fn a_profile_phoenix_let_go_is_as_it_was() {
        let held = RefCell::new(Some(r#"{"user_profile":{"pronouns":"she/her"}}"#.to_owned()));
        let ask = |_: u64| held.borrow().clone();
        let seen = Profiled::new(pronouns);
        assert_eq!(seen.get_with(&ask, 1), Some(Some("she/her".into())));
        *held.borrow_mut() = None;
        assert!((0..KNOWN_EVERY).all(|_| !seen.recheck_with(&ask)));
        assert_eq!(seen.get_with(&ask, 1), Some(Some("she/her".into())));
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
