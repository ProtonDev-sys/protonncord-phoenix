//! The activities a plugin's page lists: those running now, those that ran
//! lately, and those the user set something for, each by its name and its
//! application.

use crate::presence::{self, CUSTOM_STATUS};
use serde_json::{Value, json};
use std::hash::{DefaultHasher, Hash, Hasher};

/// The most kept in all, which fits a page.
const MOST: usize = 200;

/// What a plugin keeps for an activity, such as whether it is hidden. Its
/// default is what an activity has that nothing was set for.
pub trait Setting: Clone + Default + PartialEq {
    /// Whether something is set: the activity is then kept however long
    /// ago it ran.
    fn is_set(&self) -> bool {
        *self != Self::default()
    }
    fn read(saved: &Value) -> Self;
    fn saved(&self) -> Value;
}

/// A switch for each activity.
impl Setting for bool {
    fn read(saved: &Value) -> Self {
        saved.as_bool().unwrap_or(false)
    }

    fn saved(&self) -> Value {
        json!(self)
    }
}

/// An activity the account has had, or one named on the page.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Known<S> {
    pub name: String,
    /// Its application's ID; empty when it has none, or is not known yet.
    pub app: String,
    /// Its type, once it has run.
    pub kind: Option<u64>,
    pub setting: S,
}

fn is_id(text: &str) -> bool {
    text.len() >= 15 && text.bytes().all(|byte| byte.is_ascii_digit())
}

/// The ID of an activity's application; empty for none, and for one such as
/// `0` that stands for none, which many share.
fn application(activity: &Value) -> String {
    Some(presence::application(activity)).filter(|id| is_id(id)).unwrap_or_default()
}

fn same_name(one: &str, other: &str) -> bool {
    one.trim().to_lowercase() == other.trim().to_lowercase()
}

impl<S: Setting> Known<S> {
    /// One named by what was typed: a name, or an application ID, which
    /// takes its name once it runs.
    pub fn typed(text: &str, setting: S) -> Self {
        let name: String = text.trim().chars().take(128).collect();
        let app = if is_id(&name) { name.clone() } else { String::new() };
        Self { name, app, kind: None, setting }
    }

    fn read(saved: &Value) -> Self {
        Self {
            name: presence::name(saved).to_owned(),
            app: application(saved),
            kind: saved.get("type").and_then(Value::as_u64),
            setting: S::read(saved.get("setting").unwrap_or(&Value::Null)),
        }
    }

    /// The ID of its row on the page, which stays when an application
    /// changes what its activity is called.
    pub fn row(&self) -> String {
        if is_id(&self.app) {
            return format!("activity.{}", self.app);
        }
        let mut hasher = DefaultHasher::new();
        self.name.to_lowercase().hash(&mut hasher);
        format!("activity.{:016x}", hasher.finish())
    }
}

/// The activities known, the one that started last first, and which of them
/// run now.
#[derive(Clone, Debug, PartialEq)]
pub struct List<S> {
    pub known: Vec<Known<S>>,
    running: Vec<String>,
    /// The most kept that have nothing set: what ran longest ago goes first.
    recent: usize,
}

impl<S: Setting> List<S> {
    /// None yet; at most `recent` that have nothing set are kept.
    pub fn new(recent: usize) -> Self {
        Self { known: Vec::new(), running: Vec::new(), recent }
    }

    /// The list as it was saved, with nothing running yet.
    pub fn read(saved: &[u8], recent: usize) -> Self {
        let saved: Vec<Value> = serde_json::from_slice(saved).unwrap_or_default();
        let mut list = Self::new(recent);
        list.known = saved.iter().map(Known::read).filter(|known| !known.name.trim().is_empty()).collect();
        list.trim();
        list
    }

    /// The list to save.
    pub fn saved(&self) -> Vec<u8> {
        let known: Vec<Value> = self
            .known
            .iter()
            .map(|known| json!({ "name": known.name, "application_id": known.app, "type": known.kind, "setting": known.setting.saved() }))
            .collect();
        Value::Array(known).to_string().into_bytes()
    }

    fn at(&self, name: &str, app: &str) -> Option<usize> {
        // The application says more than the name, which some change.
        let by_app = || self.known.iter().position(|known| !app.is_empty() && known.app == app);
        by_app().or_else(|| self.known.iter().position(|known| same_name(&known.name, name)))
    }

    /// What `activity` is known as, which the custom status never is.
    pub fn find(&self, activity: &Value) -> Option<&Known<S>> {
        if presence::kind(activity) == CUSTOM_STATUS {
            return None;
        }
        self.at(presence::name(activity), &application(activity)).map(|at| &self.known[at])
    }

    /// The one whose row on the page has the ID `row`.
    pub fn of_row(&mut self, row: &str) -> Option<&mut Known<S>> {
        self.known.iter_mut().find(|known| known.row() == row)
    }

    /// Sets something for the one that was typed: its name or its
    /// application's ID.
    pub fn set(&mut self, typed: &str, setting: S) {
        let typed = Known::typed(typed, setting);
        if typed.name.is_empty() {
            return;
        }
        match self.at(&typed.name, &typed.app) {
            Some(at) => self.known[at].setting = typed.setting,
            None => self.known.insert(0, typed),
        }
        self.trim();
    }

    /// Takes the activities of a presence: those running now. Returns
    /// whether the page shows anything else for it.
    pub fn meet(&mut self, activities: &[Value]) -> bool {
        let before = self.clone();
        let mut running = Vec::new();
        for activity in activities {
            let name = presence::name(activity).trim();
            if presence::kind(activity) == CUSTOM_STATUS || name.is_empty() {
                continue;
            }
            let app = application(activity);
            let mut known = match self.at(name, &app) {
                Some(at) if before.runs(&self.known[at]) => {
                    let known = &mut self.known[at];
                    name.clone_into(&mut known.name);
                    known.kind = Some(presence::kind(activity));
                    if !app.is_empty() {
                        known.app = app;
                    }
                    running.push(known.row());
                    continue;
                }
                Some(at) => self.known.remove(at),
                None => Known::default(),
            };
            name.clone_into(&mut known.name);
            known.kind = Some(presence::kind(activity));
            if !app.is_empty() {
                known.app = app;
            }
            // One known by its ID and by its name as well is one.
            while let Some(at) = self.known.iter().position(|other| same_name(&other.name, name)) {
                let other = self.known.remove(at);
                if !known.setting.is_set() {
                    known.setting = other.setting;
                }
            }
            running.push(known.row());
            self.known.insert(0, known);
        }
        self.running = running;
        self.trim();
        *self != before
    }

    pub fn runs(&self, known: &Known<S>) -> bool {
        self.running.contains(&known.row())
    }

    /// What runs now, then the rest, for the page.
    pub fn shown(&self) -> impl Iterator<Item = &Known<S>> {
        self.known.iter().filter(|known| self.runs(known)).chain(self.known.iter().filter(|known| !self.runs(known)))
    }

    fn trim(&mut self) {
        let mut recent = 0;
        self.known.retain(|known| {
            recent += usize::from(!known.setting.is_set());
            known.setting.is_set() || recent <= self.recent
        });
        self.known.truncate(MOST);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(list: &List<bool>) -> Vec<&str> {
        list.shown().map(|known| known.name.as_str()).collect()
    }

    fn is_set(list: &List<bool>, activity: &Value) -> bool {
        list.find(activity).is_some_and(|known| known.setting)
    }

    #[test]
    fn a_name_may_have_a_comma_and_an_id_takes_its_name() {
        let mut list = List::new(5);
        for typed in ["Chess", " 356875570916753438 ", "Papers, Please", " "] {
            list.set(typed, true);
        }
        assert_eq!(names(&list), ["Papers, Please", "356875570916753438", "Chess"]);
        assert!(is_set(&list, &json!({"name": "papers, please", "type": 0})));
        assert!(!is_set(&list, &json!({"name": "Please", "type": 0})));
        let game = json!({"name": "Minecraft", "type": 0, "application_id": "356875570916753438"});
        assert!(is_set(&list, &game));
        assert!(list.meet(std::slice::from_ref(&game)));
        assert_eq!(names(&list), ["Minecraft", "Papers, Please", "Chess"]);
        assert!(is_set(&list, &game), "still, under its name");
        // The custom status is never one of them, whatever it says.
        assert!(!is_set(&list, &json!({"name": "Chess", "type": 4})));
        assert!(!list.meet(&[game, json!({"name": "Custom Status", "type": 4})]), "nothing new to show");
    }

    #[test]
    fn what_ran_stays_listed_after_it_ends() {
        let mut list = List::<bool>::new(5);
        let (chess, tune) = (json!({"name": "Chess", "type": 0}), json!({"name": "Tune", "type": 2}));
        assert!(list.meet(&[chess.clone(), tune]));
        assert_eq!(names(&list), ["Tune", "Chess"]);
        assert!(list.runs(&list.known[0]) && list.runs(&list.known[1]));
        assert!(list.meet(std::slice::from_ref(&chess)));
        assert_eq!(names(&list), ["Chess", "Tune"], "what runs comes first");
        assert!(!list.meet(&[chess]));
        assert!(list.meet(&[]));
        assert_eq!(list.shown().filter(|known| list.runs(known)).count(), 0);
    }

    #[test]
    fn an_application_with_a_new_name_is_listed_once_with_what_was_set() {
        let mut list = List::<bool>::read(
            br#"[{"name":"Song one","application_id":"111111111111111111","type":2,"setting":true},{"name":"Song two"},{"type":3}]"#,
            5,
        );
        assert_eq!(list.known.len(), 2);
        let row = list.known[0].row();
        let song = json!({"name": "Song two", "type": 2, "application_id": 111_111_111_111_111_111_u64});
        assert!(is_set(&list, &song));
        list.meet(&[song]);
        assert_eq!(names(&list), ["Song two"]);
        assert!(list.known[0].setting);
        assert_eq!(list.known[0].row(), row, "the same row");
        assert_eq!(List::<bool>::read(&list.saved(), 5).known, list.known);
        assert_eq!(List::<bool>::read(b"not json", 5), List::new(5));
        // Its name goes on changing while it runs.
        assert!(list.meet(&[json!({"name": "Song three", "type": 2, "application_id": "111111111111111111"})]));
        assert_eq!(names(&list), ["Song three"]);
        assert!(list.of_row(&row).unwrap().setting);
    }

    #[test]
    fn an_id_that_stands_for_no_application_is_no_match() {
        let mut list = List::new(5);
        list.set("Chess", true);
        list.meet(&[json!({"name": "Chess", "type": 0, "application_id": "0"})]);
        assert!(!is_set(&list, &json!({"name": "Tetris", "type": 0, "application_id": "0"})));
    }

    #[test]
    fn only_so_many_with_nothing_set_are_kept() {
        let mut list = List::new(3);
        list.set("Hidden", true);
        for at in 0..8 {
            list.meet(&[json!({"name": format!("Game {at}"), "type": 0})]);
        }
        assert_eq!(names(&list), ["Game 7", "Game 6", "Game 5", "Hidden"]);
        // One set back to nothing is one of those that ran.
        list.set("hidden", false);
        assert_eq!(names(&list), ["Game 7", "Game 6", "Game 5"]);
    }
}
