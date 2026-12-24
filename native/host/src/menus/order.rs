//! The order of Phoenix's right-click menus. Phoenix lists all it can do to
//! whatever was clicked and to what holds it: a link's menu has two items
//! for the link among some twenty for its message. Here what the menu was
//! opened on comes first, then what is used every day, and the rest goes
//! into one submenu at the end.
//!
//! This decides by the items' IDs, which are the same in every language.
//! An item this does not know keeps to the safe side of its menu: a
//! message's goes into the submenu, and any other menu's stays where it is.
//! `translation::phoenix::fold` moves the native items.

/// The ID of the submenu.
pub(crate) const MORE: &str = "protoncord-more";
/// What the ID of a plugin's item starts with, before its place in the menu.
pub(crate) const PLUGIN: &str = "protoncord-menu-";
/// The same, for one that is about what was clicked: a link's, an image's
/// or an emoji's item, or one of the row a message is drawn as.
pub(crate) const PLUGIN_HERE: &str = "protoncord-here-";

/// Phoenix's Apps submenu holds a submenu for each app. Phoenix's menus go
/// no deeper than that, so it stands beside the host's submenu, not in it.
pub(crate) const APPS: &str = "apps";

/// A submenu of fewer entries than this hides more than it tidies.
const LEAST: usize = 3;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Menu {
    Message,
    User,
    Channel,
    Server,
}

/// An entry of a native menu.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Entry {
    /// The line between two sections.
    Line,
    /// The title of the entries after it.
    Title,
    /// Something drawn, as the row of quick reactions.
    Custom,
    /// An item or a submenu, with its ID if it has one.
    Item(Option<String>),
    /// Left out: a submenu with nothing in it, or an item of `USELESS`.
    LeftOut,
}

/// What stands at a place of the arranged menu.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Place {
    Line,
    /// The entry that was at this index.
    Entry(usize),
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Order {
    /// What stays in sight, up to and with the line above the submenu.
    pub(crate) front: Vec<Place>,
    /// The submenu's label and its places, none if there is no submenu.
    pub(crate) label: &'static str,
    pub(crate) folded: Vec<Place>,
}

/// Items for a link or for text selected in a message.
const LINK: &[&str] =
    &["copy", "search-google", "copy-native-link", "open-native-link", "copy-native-contact", "native-send-sms"];
/// Items for an image, a file, an emoji or a sticker.
const MEDIA: &[&str] = &[
    "copy-image",
    "save-image",
    "share-image",
    "save-voice-message-audio",
    "copy-image-link",
    "open-image-link",
    "favorite",
    "unfavorite",
    "copy-item-id",
];
/// What stays beside an image's items: a picture is often the whole
/// message.
const BESIDE_MEDIA: &[&str] = &["reply", "delete"];
/// What a message's menu goes without: the bar over the message has it.
const USELESS: &[&str] = &["add-reaction"];
const MESSAGE: &[&str] = &[
    "resend",
    "edit",
    "reply",
    "forward",
    "copy-text",
    "translate",
    "revert-translation",
    "protoncord-translate",
    "protoncord-translating",
    "protoncord-untranslate",
    "delete",
];
const SERVER: &[&str] = &[
    "mark-guild-read",
    "invite-people",
    "mute-guild",
    "unmute-guild",
    "guild-notifications",
    "guild-settings",
    "leave",
];
/// What of a user's menu goes into the submenu. Some items have a `row-`
/// before their ID in the member list.
const USER_RARE: &[&str] = &[
    "try-display-name-style",
    "note",
    "friend-nickname",
    "favorites-add",
    "favorites-remove",
    "pin",
    "pin-dm",
    "mark-channel-unread",
    "make-dm-owner",
    "change-identity",
    "invite-to-server",
    "ignore",
    "block",
    "roles",
    "mod-view",
    "verify-member",
    "timeout",
    "remove-timeout",
    "kick",
    "ban",
    "remove-from-thread",
    "call-tile-popout",
    "no-video-hide",
    "voice-move",
    "secure-frames-user-verification",
    "e2ee-verify",
];
const CHANNEL_RARE: &[&str] = &["mark-channel-unread"];
/// The channel's own item; what follows it changes the server's list.
const EDIT_CHANNEL: &str = "edit-channel-";
const DEVELOPER: &str = "devmode-copy-id";

#[derive(Clone, Copy, PartialEq, Eq)]
enum Part {
    /// First, with no lines between them.
    Clicked,
    /// After those, with no lines between them either.
    Beside,
    Front,
    Rest,
    /// Beside the submenu, or with the rest where there is none.
    Apps,
}

/// `entry` of `menu`, or that it is left out.
pub(crate) fn wanted(menu: Menu, entry: Entry) -> Entry {
    match &entry {
        Entry::Item(Some(id)) if menu == Menu::Message && USELESS.contains(&id.as_str()) => Entry::LeftOut,
        _ => entry,
    }
}

/// The order for `menu`, or `None` where it is best left as Phoenix built
/// it. Every entry but the lines and [`Entry::LeftOut`] has a place in it.
pub(crate) fn order(menu: Menu, entries: &[Entry]) -> Option<Order> {
    let ids: Vec<Option<&str>> = entries
        .iter()
        .map(|entry| match entry {
            Entry::Item(id) => id.as_deref(),
            _ => None,
        })
        .collect();
    let has = |known: &[&str]| ids.iter().flatten().filter(|id| known.contains(id)).count();
    // Whether an entry is about what was clicked, in a message's menu.
    let media = has(MEDIA) > 0;
    let clicked = media || has(LINK) > 0;
    let recognised = match menu {
        Menu::Message => clicked || has(MESSAGE) >= 2,
        Menu::Server => has(SERVER) >= 2,
        Menu::User | Menu::Channel => true,
    };
    if !recognised {
        return None;
    }
    let edit = ids.iter().position(|id| id.is_some_and(|id| id.starts_with(EDIT_CHANNEL)));
    let part = |index: usize| -> Part {
        let id = ids[index];
        let is = |known: &[&str]| id.is_some_and(|id| known.contains(&id));
        let starts = |start: &str| id.is_some_and(|id| id.starts_with(start));
        let front = |yes: bool| if yes { Part::Front } else { Part::Rest };
        if id == Some(APPS) {
            return Part::Apps;
        }
        match menu {
            Menu::Message if clicked => {
                if is(LINK) || is(MEDIA) || starts(PLUGIN_HERE) {
                    Part::Clicked
                } else if media && is(BESIDE_MEDIA) {
                    Part::Beside
                } else {
                    Part::Rest
                }
            }
            Menu::Message => front(is(MESSAGE) || starts(PLUGIN_HERE) || entries[index] == Entry::Custom),
            Menu::Server => front(is(SERVER)),
            Menu::User => {
                let plain = id.map(|id| id.strip_prefix("row-").unwrap_or(id));
                let rare = plain.is_some_and(|id| USER_RARE.contains(&id));
                front(!(rare || starts(PLUGIN) || starts(DEVELOPER)))
            }
            Menu::Channel => {
                let after_edit = edit.is_some_and(|edit| index > edit);
                front(!(after_edit || is(CHANNEL_RARE) || starts(PLUGIN) || starts(DEVELOPER)))
            }
        }
    };

    // Each entry's part and section; a title goes where the entry after it
    // does.
    let mut placed: Vec<(usize, Part, usize)> = Vec::new();
    let mut section = 0;
    for (index, entry) in entries.iter().enumerate() {
        match entry {
            Entry::Line => section += 1,
            Entry::LeftOut => {}
            Entry::Title => {
                let titled = (index + 1..entries.len()).find(|&next| !matches!(entries[next], Entry::Title | Entry::LeftOut));
                let part = titled.filter(|&next| entries[next] != Entry::Line).map_or(Part::Rest, part);
                placed.push((index, part, section));
            }
            _ => placed.push((index, part(index), section)),
        }
    }
    let folds = placed.iter().filter(|(_, part, _)| *part == Part::Rest).count() >= LEAST;
    if !folds {
        for (_, part, _) in placed.iter_mut().filter(|(_, part, _)| *part == Part::Apps) {
            *part = Part::Rest;
        }
    }
    let of = |wanted: Part| placed.iter().filter(move |(_, part, _)| *part == wanted);
    let sections = |part: Part| sections_of(&placed, |of| of == part);
    let together = |part: Part| of(part).map(|&(index, ..)| Place::Entry(index)).collect::<Vec<_>>();

    if !folds && !clicked {
        if !entries.contains(&Entry::LeftOut) {
            return None;
        }
        // Phoenix's order, without what is empty.
        return Some(Order { front: sections_of(&placed, |_| true), label: "", folded: Vec::new() })
            .filter(|order| !order.front.is_empty());
    }
    let rest = sections(Part::Rest);
    let (shown, folded) = if folds { (Vec::new(), rest) } else { (rest, Vec::new()) };
    let mut front = Vec::new();
    for group in [together(Part::Clicked), sections(Part::Front), together(Part::Beside), shown] {
        if !front.is_empty() && !group.is_empty() {
            front.push(Place::Line);
        }
        front.extend(group);
    }
    if front.is_empty() {
        return None;
    }
    if folds {
        front.push(Place::Line);
        front.extend(together(Part::Apps));
    }
    // Beside a link's own items, what is left is its message's.
    let label = if clicked && !media { "Message" } else { "More" };
    Some(Order { front, label, folded })
}

/// The entries whose part is `wanted`, with a line where Phoenix had one
/// between them.
fn sections_of(placed: &[(usize, Part, usize)], wanted: impl Fn(Part) -> bool) -> Vec<Place> {
    let mut places = Vec::new();
    let mut last = None;
    for &(index, part, section) in placed {
        if !wanted(part) {
            continue;
        }
        if last.is_some_and(|last| last != section) {
            places.push(Place::Line);
        }
        last = Some(section);
        places.push(Place::Entry(index));
    }
    places
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A menu written as its IDs: `-` a line, `#` a title, `*` something
    /// drawn, `?` an item without an ID, `0` an empty submenu.
    fn entries(menu: &str) -> Vec<Entry> {
        menu.split_whitespace()
            .map(|entry| match entry {
                "-" => Entry::Line,
                "#" => Entry::Title,
                "*" => Entry::Custom,
                "?" => Entry::Item(None),
                "0" => Entry::LeftOut,
                id => Entry::Item(Some(id.to_owned())),
            })
            .collect()
    }

    fn written(entries: &[Entry], places: &[Place]) -> String {
        let written = places.iter().map(|place| match place {
            Place::Line => "-",
            Place::Entry(index) => match &entries[*index] {
                Entry::Line => panic!("a line of Phoenix's is kept"),
                Entry::LeftOut => panic!("what is left out is kept"),
                Entry::Title => "#",
                Entry::Custom => "*",
                Entry::Item(None) => "?",
                Entry::Item(Some(id)) => id,
            },
        });
        written.collect::<Vec<_>>().join(" ")
    }

    /// The arranged menu, `front > label: folded`, having checked that
    /// nothing was lost or doubled.
    fn arranged(menu: Menu, text: &str) -> String {
        let entries: Vec<Entry> = entries(text).into_iter().map(|entry| wanted(menu, entry)).collect();
        let Some(order) = order(menu, &entries) else { return "as it is".into() };
        let mut kept: Vec<usize> = order
            .front
            .iter()
            .chain(&order.folded)
            .filter_map(|place| match place {
                Place::Entry(index) => Some(*index),
                Place::Line => None,
            })
            .collect();
        kept.sort_unstable();
        let all: Vec<usize> = (0..entries.len()).filter(|&index| !matches!(entries[index], Entry::Line | Entry::LeftOut)).collect();
        assert_eq!(kept, all, "{text}");
        let front = written(&entries, &order.front);
        if order.folded.is_empty() { front } else { format!("{front} > {}: {}", order.label, written(&entries, &order.folded)) }
    }

    const PLAIN: &str = "* add-reaction reactions - reply forward thread - copy-text protoncord-translate pin apps \
         mark-unread copy-link tts - report - copy-id - protoncord-menu-0 protoncord-menu-1";

    #[test]
    fn a_message_shows_what_is_used_daily() {
        assert_eq!(
            arranged(Menu::Message, PLAIN),
            "* - reply forward - copy-text protoncord-translate - apps > More: reactions - thread - pin \
             mark-unread copy-link tts - report - copy-id - protoncord-menu-0 protoncord-menu-1"
        );
    }

    #[test]
    fn a_link_comes_first_and_its_message_is_one_step_away() {
        let menu = PLAIN.replace("- report", "- copy-native-link open-native-link - report") + " protoncord-here-2";
        let shown = arranged(Menu::Message, &menu);
        assert!(shown.starts_with("copy-native-link open-native-link protoncord-here-2 - apps > Message: * reactions - reply"), "{shown}");
    }

    #[test]
    fn an_image_keeps_reply_and_delete_beside_it() {
        assert_eq!(
            arranged(
                Menu::Message,
                "add-reaction edit reply - copy-text pin - delete - copy-image save-image - copy-native-link open-native-link - copy-id"
            ),
            "copy-image save-image copy-native-link open-native-link - reply delete - > More: edit - copy-text pin - copy-id"
        );
    }

    #[test]
    fn selected_text_is_what_was_clicked() {
        assert_eq!(
            arranged(Menu::Message, "copy search-google - add-reaction reply - copy-text"),
            "copy search-google - reply - copy-text"
        );
        // Too little left to fold is shown below.
        assert_eq!(arranged(Menu::Message, "reply - apps - copy"), "copy - reply - apps");
    }

    #[test]
    fn a_user_menu_folds_what_is_rare_and_keeps_what_it_does_not_know() {
        assert_eq!(
            arranged(
                Menu::User,
                "user-profile row-mention - ? # user-volume - row-friend-nickname note - apps row-remove-friend block - roles - devmode-copy-id-0 - protoncord-menu-0"
            ),
            "user-profile row-mention - ? # user-volume - row-remove-friend - apps > More: row-friend-nickname note - block - roles - devmode-copy-id-0 - protoncord-menu-0"
        );
        assert_eq!(arranged(Menu::User, "user-profile - block devmode-copy-id-0"), "as it is");
    }

    #[test]
    fn a_friend_is_mentioned_and_removed_from_the_front() {
        assert_eq!(
            arranged(
                Menu::User,
                "mark-channel-read pin-dm favorites-add - user-profile row-mention call note friend-nickname close-dm - \
                 row-invite-to-listen-along - 0 - invite-to-server remove-friend ignore block - mute-dm - devmode-copy-id-1"
            ),
            "mark-channel-read - user-profile row-mention call close-dm - row-invite-to-listen-along - remove-friend - mute-dm - \
             > More: pin-dm favorites-add - note friend-nickname - invite-to-server ignore block - devmode-copy-id-1"
        );
    }

    #[test]
    fn an_empty_apps_menu_is_left_out() {
        let shown = arranged(Menu::Message, &PLAIN.replace(" apps", " 0"));
        assert!(shown.contains("protoncord-translate - > More: reactions"), "{shown}");
        // Its lines go with it, in a menu too short to fold as well.
        assert_eq!(arranged(Menu::User, "user-profile - 0 - block"), "user-profile - block");
        assert_eq!(arranged(Menu::User, "0"), "as it is");
    }

    #[test]
    fn a_channel_folds_what_edits_the_list() {
        assert_eq!(
            arranged(Menu::Channel, "? - invite-people channel-copy-link - ? ? - edit-channel-1 ? ? - ? - devmode-copy-id-0"),
            "? - invite-people channel-copy-link - ? ? - edit-channel-1 - > More: ? ? - ? - devmode-copy-id-0"
        );
        assert_eq!(arranged(Menu::Channel, "? - ? channel-copy-link - ? ?"), "as it is");
    }

    #[test]
    fn a_server_keeps_its_few_everyday_items() {
        assert_eq!(
            arranged(
                Menu::Server,
                "mark-guild-read - invite-people - mute-guild guild-notifications hide-muted-channels - guild-settings privacy change-identity - create-channel - leave - ?"
            ),
            "mark-guild-read - invite-people - mute-guild guild-notifications - guild-settings - leave - > More: hide-muted-channels - privacy change-identity - create-channel - ?"
        );
    }

    #[test]
    fn a_menu_it_does_not_know_is_left_alone() {
        assert_eq!(arranged(Menu::Message, "? ? ? ? ? ?"), "as it is");
        assert_eq!(arranged(Menu::Message, ""), "as it is");
        assert_eq!(arranged(Menu::Server, "? ? leave ? ? ?"), "as it is");
        assert_eq!(arranged(Menu::User, "block note apps roles"), "as it is");
    }

    #[test]
    fn a_title_goes_with_what_it_names() {
        assert_eq!(
            arranged(Menu::Server, "# leave # - # ? ? invite-people ?"),
            "# leave - invite-people - > More: # - # ? ? ?"
        );
    }
}
