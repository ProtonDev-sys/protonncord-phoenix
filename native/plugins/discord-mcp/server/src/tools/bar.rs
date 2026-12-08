//! The server bar: its folders and the order of what is in it.

use super::{Tools, given, number, s, texts, unique};
use crate::{
    bridge::Context,
    json::{self, items, merged, tidy},
    proto::{self, Bar, Entry, Field},
    schema::{count, list, server, short, text},
    time,
};
use serde_json::{Value, json};

/// The server bar as it is.
struct Loaded {
    bar: Bar,
    /// Every server the account is in: its ID and its name.
    names: Vec<(String, String)>,
    /// Servers Discord has not placed yet: they sit at the top of the bar.
    unplaced: Vec<Entry>,
    /// Whether the bar is stored the way this code writes it. Only then is
    /// it safe to change.
    understood: bool,
}

fn is_id(text: &str) -> bool {
    (15..=20).contains(&text.len()) && text.bytes().all(|byte| byte.is_ascii_digit())
}

fn load(context: &Context) -> Result<Loaded, String> {
    let answer = context.get("/users/@me/settings-proto/1", &[])?;
    let settings = json::from_base64(answer["settings"].as_str().unwrap_or_default()).ok_or("the settings Discord sent are not what ProtonnCord expects")?;
    let original = proto::read(&settings)?
        .into_iter()
        .find(|part| part.field == proto::FOLDERS_FIELD && part.wire == 2)
        .map(|part| match part.value {
            proto::Wire::Bytes(bytes) => bytes,
            proto::Wire::Varint(_) => Vec::new(),
        })
        .unwrap_or_default();
    let bar = proto::folders_read(&original)?;
    let servers = context.get("/users/@me/guilds", &[])?;
    let names: Vec<(String, String)> = items(&servers)
        .iter()
        .filter_map(|server| Some((server["id"].as_str()?.to_owned(), server["name"].as_str().unwrap_or_default().to_owned())))
        .collect();
    let placed: Vec<&String> = bar.entries.iter().flat_map(|entry| &entry.guild_ids).collect();
    let unplaced = names.iter().filter(|(id, _)| !placed.contains(&id)).map(|(id, _)| Entry::loose(id)).collect();
    let understood = proto::folders_write(&bar) == original && placed.iter().all(|id| is_id(id));
    Ok(Loaded { bar, names, unplaced, understood })
}

fn describe(entries: &[Entry], names: &[(String, String)]) -> Value {
    let server = |id: &String| {
        let name = names.iter().find(|(known, _)| known == id).map(|(_, name)| name.as_str());
        tidy(json!({ "id": id, "name": name }))
    };
    let bar: Vec<Value> = entries
        .iter()
        .map(|entry| match &entry.id {
            Some(folder) => tidy(json!({
                "kind": "folder",
                "folder_id": folder,
                "name": entry.name,
                "color": entry.color.filter(|color| *color != 0).map(json::colour),
                "servers": entry.guild_ids.iter().map(server).collect::<Vec<_>>(),
            })),
            None => merged(json!({ "kind": "server" }), entry.guild_ids.first().map_or(Value::Null, server)),
        })
        .collect();
    json!({ "server_bar": bar })
}

fn save(context: &Context, loaded: &Loaded, entries: Vec<Entry>) -> Result<Value, String> {
    if !loaded.understood {
        return Err("This account's server bar is stored in a way ProtonnCord does not recognise, so it was not changed. Arrange it in Discord itself.".to_owned());
    }
    let kept: Vec<Entry> = entries.into_iter().filter(|entry| !entry.guild_ids.is_empty()).collect();
    let all: Vec<String> = kept.iter().flat_map(|entry| entry.guild_ids.iter().cloned()).collect();
    for (index, id) in all.iter().enumerate() {
        if all[..index].contains(id) {
            return Err(format!("Server {id} would be in the bar twice; nothing was changed."));
        }
    }
    let bar = Bar { entries: kept, positions: loaded.bar.positions.as_ref().map(|_| all), extra: loaded.bar.extra.clone() };
    let settings = json::base64(&proto::write(&[Field::bytes(proto::FOLDERS_FIELD, proto::folders_write(&bar))]));
    context.discord("PATCH", "/users/@me/settings-proto/1", &[], Some(json!({ "settings": settings })))?;
    Ok(describe(&bar.entries, &loaded.names))
}

/// The bar's entries with every server in it, the unplaced ones first.
fn whole(loaded: &Loaded) -> Vec<Entry> {
    loaded.unplaced.iter().chain(&loaded.bar.entries).cloned().collect()
}

fn find_folder(entries: &[Entry], folder: &str) -> Result<usize, String> {
    entries
        .iter()
        .position(|entry| entry.id.as_deref() == Some(folder))
        .ok_or_else(|| format!("There is no folder {folder}; discord_list_server_folders lists them."))
}

fn require_servers(loaded: &Loaded, ids: &[String]) -> Result<(), String> {
    match ids.iter().find(|id| !loaded.names.iter().any(|(known, _)| known == *id)) {
        Some(id) => Err(format!("The account is not in server {id}.")),
        None => Ok(()),
    }
}

/// Takes `ids` out of wherever they are; a folder left empty goes when the
/// bar is saved.
fn pull(entries: &mut [Entry], ids: &[String]) {
    for entry in entries {
        entry.guild_ids.retain(|id| !ids.contains(id));
    }
}

/// Where the entry holding `server` is; the top if none does.
fn place_of(entries: &[Entry], server: Option<&String>) -> usize {
    server.and_then(|server| entries.iter().position(|entry| entry.guild_ids.contains(server))).unwrap_or(0)
}

/// A colour argument: `#rrggbb` as Discord's number.
fn colour(args: &Value) -> Result<Option<u64>, String> {
    match given(args, "color") {
        Some(written) => json::colour_number(written).map(Some).ok_or_else(|| "color must be a colour as #rrggbb.".to_owned()),
        None => Ok(None),
    }
}

const FOLDER: &str = "The folder's ID from discord_list_server_folders";

pub(super) fn add(tools: &mut Tools) {
    tools.add(
        "discord_list_server_folders",
        "The server bar in order: folders with their names, IDs and servers, and the servers outside folders. Changes nothing.",
        json!({}),
        &[],
        |context, _| {
            let loaded = load(context)?;
            Ok(merged(describe(&whole(&loaded), &loaded.names), json!({ "can_change": loaded.understood })))
        },
    );

    tools.add(
        "discord_create_server_folder",
        "Put servers in a new named folder, where the first of them was. They leave any folder they were in. Needs Organise.",
        json!({ "name": short("The folder's name", 100), "guild_ids": list(server(), "The servers, in order", 200), "color": text("A colour as #rrggbb") }),
        &["name", "guild_ids"],
        |context, args| {
            let servers = unique(texts(args, "guild_ids"));
            if servers.is_empty() {
                return Err("guild_ids must name at least one server.".to_owned());
            }
            let color = colour(args)?;
            let loaded = load(context)?;
            require_servers(&loaded, &servers)?;
            let mut entries = whole(&loaded);
            let at = place_of(&entries, servers.first());
            pull(&mut entries, &servers);
            // A folder's ID is any number of its own; Discord's are 48 bits.
            let id = (time::random() & 0xffff_ffff_ffff) + 1;
            entries.insert(at, Entry { guild_ids: servers, id: Some(id.to_string()), name: Some(s(args, "name").to_owned()), color, extra: Vec::new() });
            save(context, &loaded, entries)
        },
    );

    tools.add(
        "discord_rename_server_folder",
        "Rename a folder, and optionally recolour it. Its servers stay. Needs Organise.",
        json!({ "folder_id": text(FOLDER), "name": short("The new name", 100), "color": text("A colour as #rrggbb") }),
        &["folder_id", "name"],
        |context, args| {
            let color = colour(args)?;
            let loaded = load(context)?;
            let mut entries = whole(&loaded);
            let at = find_folder(&entries, s(args, "folder_id"))?;
            let folder = &mut entries[at];
            folder.name = Some(s(args, "name").to_owned());
            if color.is_some() {
                folder.color = color;
            }
            save(context, &loaded, entries)
        },
    );

    tools.add(
        "discord_delete_server_folder",
        "Remove a folder; its servers stay in the bar where the folder was. Leaves no server. Needs Organise.",
        json!({ "folder_id": text(FOLDER) }),
        &["folder_id"],
        |context, args| {
            let loaded = load(context)?;
            let mut entries = whole(&loaded);
            let at = find_folder(&entries, s(args, "folder_id"))?;
            let loose: Vec<Entry> = entries[at].guild_ids.iter().map(|server| Entry::loose(server)).collect();
            entries.splice(at..=at, loose);
            save(context, &loaded, entries)
        },
    );

    tools.add(
        "discord_move_servers",
        "Move servers into a folder, or out of folders into the bar. A folder left empty disappears. Needs Organise.",
        json!({
            "guild_ids": list(server(), "The servers to move, in order", 200),
            "folder_id": text("The folder to move them into; leave out to take them out of folders"),
            "position": count("Where they go: the place in the folder, or in the bar when leaving folders. Leave out for the end of the folder, or where they were", 0, 1000),
        }),
        &["guild_ids"],
        |context, args| {
            let moved = unique(texts(args, "guild_ids"));
            let loaded = load(context)?;
            require_servers(&loaded, &moved)?;
            let mut entries = whole(&loaded);
            let was = place_of(&entries, moved.first());
            pull(&mut entries, &moved);
            let position = number(args, "position").map(|position| position as usize);
            if let Some(folder) = given(args, "folder_id") {
                let folder = find_folder(&entries, folder)?;
                let folder = &mut entries[folder];
                let at = position.unwrap_or(usize::MAX).min(folder.guild_ids.len());
                folder.guild_ids.splice(at..at, moved);
            } else {
                // After the folder they left, or where the first of them stood.
                let after = usize::from(entries.get(was).is_some_and(|entry| !entry.guild_ids.is_empty()));
                let at = position.unwrap_or(was + after).min(entries.len());
                entries.splice(at..at, moved.iter().map(|server| Entry::loose(server)));
            }
            save(context, &loaded, entries)
        },
    );

    tools.add(
        "discord_reorder_server_folder",
        "Put a folder's servers in a new order. Needs Organise.",
        json!({ "folder_id": text(FOLDER), "guild_ids": list(server(), "Every server of the folder, in the new order", 200) }),
        &["folder_id", "guild_ids"],
        |context, args| {
            let loaded = load(context)?;
            let mut entries = whole(&loaded);
            let at = find_folder(&entries, s(args, "folder_id"))?;
            let folder = &mut entries[at];
            let order = unique(texts(args, "guild_ids"));
            let (mut had, mut wanted) = (folder.guild_ids.clone(), order.clone());
            had.sort();
            wanted.sort();
            if had != wanted {
                return Err("guild_ids must be exactly the folder's servers, each once.".to_owned());
            }
            folder.guild_ids = order;
            save(context, &loaded, entries)
        },
    );

    tools.add(
        "discord_move_server_bar_entry",
        "Move a folder, or a server outside folders, to another place in the server bar. Needs Organise.",
        json!({ "entry_id": text("A folder's ID, or the ID of a server outside folders"), "position": count("Its new place, 0 for the top", 0, 1000) }),
        &["entry_id", "position"],
        |context, args| {
            let loaded = load(context)?;
            let mut entries = whole(&loaded);
            let wanted = s(args, "entry_id");
            let at = entries
                .iter()
                .position(|entry| match &entry.id {
                    Some(folder) => folder == wanted,
                    None => entry.guild_ids.first().is_some_and(|server| server == wanted),
                })
                .ok_or_else(|| format!("The bar has no folder or loose server {wanted}."))?;
            let entry = entries.remove(at);
            let to = (number(args, "position").unwrap_or(0) as usize).min(entries.len());
            entries.insert(to, entry);
            save(context, &loaded, entries)
        },
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::proto::tests::{A, B, C};

    fn entries() -> Vec<Entry> {
        vec![Entry::loose(A), Entry { guild_ids: vec![B.into(), C.into()], id: Some("77".into()), name: Some("Games".into()), color: Some(0xff0000), extra: vec![] }]
    }

    #[test]
    fn the_bar_is_described_with_names_and_colours() {
        let names = vec![(A.to_owned(), "Alpha".to_owned()), (B.to_owned(), "Beta".to_owned())];
        assert_eq!(
            describe(&entries(), &names),
            json!({ "server_bar": [
                { "kind": "server", "id": A, "name": "Alpha" },
                { "kind": "folder", "folder_id": "77", "name": "Games", "color": "#ff0000", "servers": [{ "id": B, "name": "Beta" }, { "id": C }] },
            ] })
        );
    }

    #[test]
    fn servers_are_found_and_pulled_out_of_their_places() {
        let mut bar = entries();
        assert_eq!(place_of(&bar, Some(&C.to_owned())), 1);
        assert_eq!(place_of(&bar, Some(&"1".to_owned())), 0);
        assert_eq!(find_folder(&bar, "77"), Ok(1));
        assert!(find_folder(&bar, A).unwrap_err().contains("no folder"));
        pull(&mut bar, &[A.to_owned(), C.to_owned()]);
        assert!(bar[0].guild_ids.is_empty());
        assert_eq!(bar[1].guild_ids, [B]);
    }

    #[test]
    fn a_colour_is_a_colour_or_refused() {
        assert_eq!(colour(&json!({ "color": "#00ff7f" })), Ok(Some(0x00ff7f)));
        assert_eq!(colour(&json!({})), Ok(None));
        assert!(colour(&json!({ "color": "green" })).is_err());
    }
}
