//! The check `cargo xtask live-mcp` runs: it starts DiscordMCP's tool
//! server as it is installed and uses it over MCP as an AI tool would, in
//! the one test conversation it finds by name. It prints counts and
//! outcomes only: never a name, an ID, or what anyone wrote.

use crate::files::Result;
use serde_json::{Value, json};
use std::{
    fs,
    io::{BufRead, BufReader, Write},
    path::Path,
    process::{Child, ChildStdin, Command, Stdio},
    sync::mpsc::{Receiver, channel},
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

/// How long the server has to answer one request. A wait for an event is
/// the longest thing asked of it.
const PATIENCE: Duration = Duration::from_secs(360);

/// `text` without the IDs in it, and no longer than `most` characters.
fn hidden(text: &str, most: usize) -> String {
    let mut out = String::new();
    let mut digits = String::new();
    let flush = |digits: &mut String, out: &mut String| {
        out.push_str(if (15..=20).contains(&digits.len()) { "<id>" } else { digits.as_str() });
        digits.clear();
    };
    for letter in text.chars() {
        if letter.is_ascii_digit() {
            digits.push(letter);
        } else {
            flush(&mut digits, &mut out);
            out.push(letter);
        }
    }
    flush(&mut digits, &mut out);
    out.chars().take(most).collect()
}

/// Says that `what` holds, or fails the check with it.
fn passed(holds: bool, what: impl AsRef<str>) -> Result {
    if !holds {
        return Err(what.as_ref().to_owned());
    }
    println!("  ok  {}", what.as_ref());
    Ok(())
}

/// The tool server, running, with this check as its AI tool.
struct Server {
    child: Child,
    input: ChildStdin,
    answers: Receiver<Value>,
    next: u64,
}

impl Server {
    fn start(program: &Path) -> Result<Self> {
        let mut child = Command::new(program)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            // Where the plugin's folder is, it finds from where it is installed.
            .env_remove("PROTONNCORD_DISCORD_MCP_DIR")
            .spawn()
            .map_err(|error| format!("cannot start {}: {error}", program.display()))?;
        let input = child.stdin.take().ok_or("the tool server has no input")?;
        let output = child.stdout.take().ok_or("the tool server has no output")?;
        let (heard, answers) = channel();
        thread::spawn(move || {
            for line in BufReader::new(output).lines().map_while(std::result::Result::ok) {
                // What is not JSON would be a bug in the server: it is passed on to fail the check.
                let message = serde_json::from_str(&line).unwrap_or_else(|_| json!({ "error": { "message": "the server wrote a line that is not JSON" } }));
                if heard.send(message).is_err() {
                    break;
                }
            }
        });
        Ok(Self { child, input, answers, next: 1 })
    }

    /// One request and its answer.
    fn rpc(&mut self, method: &str, params: Value) -> Result<Value> {
        let id = self.next;
        self.next += 1;
        let request = json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params });
        writeln!(self.input, "{request}").and_then(|()| self.input.flush()).map_err(|error| format!("the tool server stopped listening: {error}"))?;
        let deadline = Instant::now() + PATIENCE;
        loop {
            let left = deadline.checked_duration_since(Instant::now()).ok_or_else(|| format!("{method} got no answer in 6 minutes"))?;
            let message = self.answers.recv_timeout(left).map_err(|_| format!("{method} got no answer: the tool server stopped or is stuck"))?;
            if message["id"] != id && !message["id"].is_null() {
                continue;
            }
            if !message["error"].is_null() {
                return Err(message["error"]["message"].as_str().unwrap_or("the server answered with an error").to_owned());
            }
            return Ok(message["result"].clone());
        }
    }

    /// Calls a tool: everything it answered, or what it said went wrong.
    fn whole(&mut self, name: &str, arguments: Value) -> Result<Value> {
        let result = self.rpc("tools/call", json!({ "name": name, "arguments": arguments }))?;
        if result["isError"] == true {
            return Err(result["content"][0]["text"].as_str().unwrap_or("the tool failed").to_owned());
        }
        Ok(result)
    }

    /// Calls a tool: its answer as data.
    fn call(&mut self, name: &str, arguments: Value) -> Result<Value> {
        Ok(self.whole(name, arguments)?["structuredContent"].clone())
    }

    /// Whether a tool is refused, and for `what`.
    fn refused_by(&mut self, what: &str, name: &str, arguments: Value) -> Result<bool> {
        match self.call(name, arguments) {
            Ok(_) => Ok(false),
            Err(why) if why.contains(what) => Ok(true),
            Err(why) => Err(format!("{name} failed, but not for \"{what}\": {}", hidden(&why, 200))),
        }
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn list(value: &Value) -> &[Value] {
    value.as_array().map_or(&[], Vec::as_slice)
}

/// Sends a message with `picture` to `channel` and does to it what a tool
/// can: hears it arrive, edits it, reacts to it, reads it and its file
/// back. The message's ID is put in `sent` as soon as there is one, so
/// that it is deleted whatever happens after.
fn round_trip(server: &mut Server, channel: &str, me: &Value, subscription: &str, picture: &Path, image: &[u8], sent: &mut Option<String>) -> Result {
    const THUMB: &str = "\u{1F44D}";
    let stamp = format!("mcp check {}", SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |since| since.as_millis()));
    let message = server.call("discord_send_message", json!({ "channel_id": channel, "content": stamp, "files": [picture.to_string_lossy()] }))?;
    let id = message["id"].as_str().ok_or("the message sent has no ID")?.to_owned();
    *sent = Some(id.clone());
    let files = list(&message["attachments"]).len();
    let as_written = message["content"] == stamp.as_str();
    passed(
        as_written && files == 1,
        format!("a message with a file is sent (text {}as written, {files} file, kind {})", if as_written { "" } else { "not " }, message["type"]),
    )?;
    let about = json!({ "channel_id": channel, "message_id": id });

    let heard = server.call("discord_wait_for_message", json!({ "subscription_id": subscription, "timeout_seconds": 30 }))?;
    passed(
        list(&heard["events"]).iter().any(|event| event["event"] == "message_create" && event["message"]["id"] == id.as_str()),
        "it arrives as an event on the subscription",
    )?;

    let edited = format!("{stamp} edited");
    let changed = server.call("discord_edit_message", json!({ "channel_id": channel, "message_id": id, "content": edited }))?;
    passed(changed["content"] == edited.as_str(), "it is edited")?;
    server.call("discord_add_reaction", json!({ "channel_id": channel, "message_id": id, "emoji": THUMB }))?;
    let now = server.call("discord_get_message", about.clone())?;
    let reacted = list(&now["reactions"]).iter().any(|reaction| reaction["mine"] == true && reaction["count"] == 1);
    passed(!now["edited"].is_null() && now["edited"] != false && reacted, "it is read back edited, with the reaction")?;
    let reactions = server.call("discord_list_reactions", json!({ "channel_id": channel, "message_id": id, "emoji": THUMB }))?;
    passed(list(&reactions["users"]).len() == 1 && reactions["users"][0]["id"] == me["id"], "the reaction is the account's")?;
    server.call("discord_remove_reaction", json!({ "channel_id": channel, "message_id": id, "emoji": THUMB }))?;

    let fetched = server.whole("discord_download_attachment", about.clone())?;
    let path = fetched["structuredContent"]["download"]["path"].as_str().ok_or("the download has no path")?;
    let same = fs::read(path).is_ok_and(|bytes| bytes == image);
    let _ = fs::remove_file(path);
    passed(
        same && list(&fetched["content"]).iter().any(|part| part["type"] == "image"),
        "its file is downloaded back, the same bytes, and shown as an image",
    )?;

    let around = server.call("discord_get_message_context", json!({ "channel_id": channel, "message_id": id, "limit": 5 }))?;
    passed(list(&around["messages"]).iter().any(|message| message["id"] == id.as_str()), "it is read with the messages around it")?;
    let many = server.call("discord_bulk_read_messages", json!({ "channel_id": channel, "limit": 120 }))?;
    let count = many["count"].as_u64().unwrap_or(0);
    passed(
        count >= 1 && list(&many["messages"]).last().is_some_and(|last| last["id"] == id.as_str()),
        format!("{count} messages are read in pages, oldest first"),
    )
}

/// Uses the tool server at `program` as an AI tool would, in the DM with
/// the user named `wanted`. `scratch` is a folder for the file it sends.
pub fn check(program: &Path, wanted: &str, scratch: &Path) -> Result {
    let mut server = Server::start(program)?;
    let server = &mut server;
    let hello = server.rpc("initialize", json!({ "protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": { "name": "live-check", "version": "1" } }))?;
    let tools = list(&server.rpc("tools/list", json!({}))?["tools"]).len();
    passed(
        hello["serverInfo"] == json!({ "name": "discord-mcp", "version": env!("CARGO_PKG_VERSION") }) && tools == 100,
        format!("the installed server answers MCP as this build, with {tools} tools"),
    )?;

    // Discord signs in a little after the plugin starts.
    let mut status = Value::Null;
    for _ in 0..60 {
        status = server.call("discord_connection_status", json!({})).unwrap_or(Value::Null);
        if status["signed_in"] == true {
            break;
        }
        thread::sleep(Duration::from_secs(2));
    }
    let allowed = &status["allowed"];
    passed(
        status["signed_in"] == true && allowed["read"] == true && allowed["friends"] == false && allowed["pings"] == false,
        "Discord is signed in; the switches are at their defaults",
    )?;

    let me = server.call("discord_get_me", json!({}))?;
    let is_id = me["id"].as_str().is_some_and(|id| !id.is_empty() && id.bytes().all(|byte| byte.is_ascii_digit()));
    passed(is_id && me.get("email").is_none() && me.get("phone").is_none(), "the account is named, without its email or phone number")?;
    let whole = server.call("discord_api_request", json!({ "path": "/users/@me" }))?;
    let body = &whole["body"];
    passed(
        whole["status"] == 200 && body["id"] == me["id"] && ["email", "phone", "token"].iter().all(|kept| body.get(kept).is_none()),
        "a raw request for the account carries no email, phone number or token",
    )?;

    let servers = server.call("discord_list_servers", json!({}))?["servers"].clone();
    passed(servers.is_array(), format!("{} servers are listed", list(&servers).len()))?;
    let bar = server.call("discord_list_server_folders", json!({}))?;
    let folders = list(&bar["server_bar"]).iter().filter(|entry| entry["kind"] == "folder").count();
    let in_bar: Vec<&Value> =
        list(&bar["server_bar"]).iter().flat_map(|entry| if entry["kind"] == "folder" { list(&entry["servers"]).iter().collect() } else { vec![entry] }).collect();
    let known = |server: &Value| list(&servers).iter().any(|one| one["id"] == server["id"]);
    passed(
        bar["can_change"] == true && in_bar.len() == list(&servers).len() && in_bar.iter().all(|server| known(server)),
        format!("the server bar is read: {folders} folders, every server in it once"),
    )?;
    let first_server = list(&servers).first().and_then(|server| server["id"].as_str()).map(str::to_owned);
    if let Some(first) = &first_server {
        let channels = server.call("discord_list_server_channels", json!({ "server_id": first }))?;
        passed(channels["categories"].is_array(), "a server's channels are listed")?;
    }
    let friends = server.call("discord_list_friends", json!({ "kind": "all" }))?;
    passed(friends["people"].is_array(), format!("{} friends, requests and blocks are listed", list(&friends["people"]).len()))?;

    let dms = server.call("discord_list_dms", json!({ "limit": 500 }))?;
    let lower = wanted.to_lowercase();
    let found: Vec<&Value> = list(&dms["conversations"])
        .iter()
        .filter(|dm| dm["type"] == "dm" && list(&dm["recipients"]).iter().any(|user| user["name"] == wanted || user["username"] == lower.as_str()))
        .collect();
    passed(found.len() == 1, format!("the test conversation is found by name among {} DMs", list(&dms["conversations"]).len()))?;
    let channel = found[0]["id"].as_str().ok_or("the test conversation has no ID")?.to_owned();
    let other = found[0]["recipients"][0]["id"].clone();

    let read = server.call("discord_read_messages", json!({ "channel_id": channel, "limit": 5 }))?;
    passed(
        read["messages"].is_array() && list(&read["messages"]).iter().all(|message| message["id"].is_string() && message["author"]["id"].is_string()),
        format!("the conversation's newest {} messages are read", list(&read["messages"]).len()),
    )?;

    // What is off is refused, and says which switch.
    passed(server.refused_by("Friends and DMs", "discord_open_dm", json!({ "user_id": me["id"] }))?, "opening a DM is refused while Friends and DMs is off")?;
    passed(
        server.refused_by("Anything else", "discord_api_request", json!({ "method": "PATCH", "path": "/users/@me", "body": {} }))?,
        "changing the profile is refused while Anything else is off",
    )?;
    passed(
        server.refused_by("Join and leave servers", "discord_leave_server", json!({ "server_id": "100000000000000000" }))?,
        "leaving a server is refused while that switch is off",
    )?;
    // What is not what a tool takes never reaches Discord.
    passed(
        server.refused_by("must be an ID", "discord_read_messages", json!({ "channel_id": "1/../../users/@me" }))?,
        "an ID that is not one is refused before anything is asked",
    )?;

    let subscribed = server.call("discord_subscribe_channel", json!({ "channel_id": channel, "include_own": true }))?;
    let subscription = subscribed["subscription"].as_str().ok_or("subscribing returned no subscription")?.to_owned();
    passed(true, "a subscription to the conversation is open")?;

    fs::create_dir_all(scratch).map_err(|error| format!("cannot create {}: {error}", scratch.display()))?;
    let picture = scratch.join("check.png");
    let image = crate::live::solid_png(16, 16, [0x5a, 0x5a, 0x5a]);
    fs::write(&picture, &image).map_err(|error| format!("cannot write {}: {error}", picture.display()))?;
    let mut sent = None;
    let outcome = round_trip(server, &channel, &me, &subscription, &picture, &image, &mut sent);
    let _ = fs::remove_file(&picture);
    // Whatever happened to it, the message does not stay.
    if let Some(id) = &sent {
        let about = json!({ "channel_id": channel, "message_id": id });
        server.call("discord_delete_own_message", about.clone())?;
        passed(server.call("discord_get_message", about).is_err(), "it is deleted")?;
    }
    outcome?;

    let ended = server.call("discord_unsubscribe", json!({ "subscription_id": subscription }))?;
    let left = server.call("discord_list_subscriptions", json!({}))?;
    passed(ended["removed"] == 1 && list(&left["subscriptions"]).is_empty(), "the subscription is ended")?;

    // Search lags a new message; only that Discord answers is checked.
    match server.call("discord_search_messages", json!({ "channel_id": channel, "content": "mcp check", "limit": 5 })) {
        Ok(found) => passed(found["total"].is_number(), format!("search answered with {} matches", found["total"]))?,
        Err(why) => passed(why.to_lowercase().contains("index"), "search answered that it is still indexing")?,
    }

    let open = server.call("discord_get_open_channel", json!({}))?;
    passed(open.get("open").is_some(), "what the window shows is told")?;

    // The rest of what only reads, each asked once. Discord changes these
    // routes now and then: one that fails is listed, and fails the check.
    let mut reads = vec![
        ("discord_get_channel", json!({ "channel_id": channel })),
        ("discord_list_conversation_members", json!({ "channel_id": channel })),
        ("discord_list_pins", json!({ "channel_id": channel })),
        ("discord_get_user", json!({ "user_id": other })),
        ("discord_get_note", json!({ "user_id": other })),
        ("discord_get_mentions", json!({ "limit": 1 })),
        ("discord_list_commands", json!({ "channel_id": channel, "limit": 1 })),
        ("discord_api_request", json!({ "path": "/users/@me/settings" })),
    ];
    if let Some(first) = &first_server {
        let listed = server.call("discord_list_server_channels", json!({ "server_id": first }))?;
        let channels = list(&listed["uncategorised"]).iter().chain(list(&listed["categories"]).iter().flat_map(|category| list(&category["channels"])));
        let text = channels.into_iter().find(|one| one["type"] == "text").map(|one| one["id"].clone());
        reads.extend([
            ("discord_get_server", json!({ "server_id": first })),
            ("discord_list_server_roles", json!({ "server_id": first })),
            ("discord_list_server_emojis", json!({ "server_id": first })),
            ("discord_list_server_members", json!({ "server_id": first, "limit": 5 })),
            ("discord_get_member", json!({ "server_id": first, "user_id": me["id"] })),
            ("discord_list_server_events", json!({ "server_id": first })),
        ]);
        if let Some(text) = text {
            reads.extend([
                ("discord_list_threads", json!({ "channel_id": text, "limit": 1 })),
                ("discord_read_messages", json!({ "channel_id": text, "limit": 1 })),
            ]);
        }
    }
    let asked = reads.len();
    let mut failed = 0;
    for (name, arguments) in reads {
        let outcome = match server.call(name, arguments) {
            Ok(answer) => answer["status"].as_u64().filter(|status| *status >= 400).map(|status| format!("HTTP {status}")),
            Err(why) => Some(hidden(&why, 160)),
        };
        if let Some(outcome) = outcome {
            println!("  --  {name}: {outcome}");
            failed += 1;
        }
    }
    passed(failed == 0, format!("{asked} more reading tools answer"))?;
    println!("The tool server did everything asked of it.");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_are_hidden_from_what_is_printed() {
        assert_eq!(hidden("no channel 123456789012345678 in 40 servers", 80), "no channel <id> in 40 servers");
        assert_eq!(hidden("123456789012345678", 80), "<id>");
        assert_eq!(hidden("code 50001, 12345678901234567890123 digits", 80), "code 50001, 12345678901234567890123 digits");
        assert_eq!(hidden("abcdef", 3), "abc");
    }
}
