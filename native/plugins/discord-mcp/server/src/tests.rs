//! Tests of the tool server against a stand-in for the plugin: no
//! Discord, no ProtonnCord, no network.

use crate::{
    Context, Fetched, Files, VERSION, Web, call_tool,
    json::{self},
    proto::{
        self, Field, Wire,
        tests::{A, B, C, fixed},
    },
    serve, time,
};
use serde_json::{Value, json};
use std::{
    fs,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    thread,
    time::Duration,
};

const CHANNEL: &str = "500000000000000005";
const OTHER: &str = "600000000000000006";
const SERVER: &str = "400000000000000040";
const MESSAGE: &str = "123456789012345678";
const D: &str = "100000000000000004";

fn secret() -> String {
    "s".repeat(64)
}

/// File servers that answer every download with a three-byte image and
/// remember what was uploaded.
#[derive(Default)]
struct FileServers {
    puts: Mutex<Vec<(String, usize)>>,
}

struct Shared(Arc<FileServers>);

impl Web for Shared {
    fn get(&self, _: &url::Url, _: usize) -> Result<Fetched, String> {
        Ok(Fetched { status: 200, content_type: Some("image/png".to_owned()), bytes: vec![1, 2, 3] })
    }

    fn put(&self, url: &url::Url, bytes: &[u8]) -> Result<u32, String> {
        self.0.puts.lock().unwrap().push((url.to_string(), bytes.len()));
        Ok(200)
    }
}

type Query = Vec<(String, String)>;

fn value<'a>(query: &'a Query, name: &str) -> Option<&'a str> {
    query.iter().find(|(known, _)| known == name).map(|(_, value)| value.as_str())
}

fn values<'a>(query: &'a Query, name: &str) -> Vec<&'a str> {
    query.iter().filter(|(known, _)| known == name).map(|(_, value)| value.as_str()).collect()
}

fn query_of(path: &str) -> Query {
    url::form_urlencoded::parse(path.split_once('?').map_or("", |(_, query)| query).as_bytes()).into_owned().collect()
}

/// A stand-in for the plugin: it answers the requests put in its folder
/// the way the test says, and remembers them.
struct Stand {
    context: Context,
    asked: Arc<Mutex<Vec<Value>>>,
    files: Arc<FileServers>,
    stop: Arc<AtomicBool>,
    plugin: Option<thread::JoinHandle<()>>,
}

impl Stand {
    /// A plugin that answers a request for `tool` with what `answer`
    /// gives; the text `never` is no answer at all.
    fn new(answer: impl Fn(&str, &Value) -> Result<Value, String> + Send + 'static) -> Self {
        let folder = std::env::temp_dir().join(format!("protonncord-mcp-test-{}", time::request_id()));
        let (requests, responses) = (folder.join("requests"), folder.join("responses"));
        fs::create_dir_all(&requests).unwrap();
        fs::create_dir_all(&responses).unwrap();
        fs::write(folder.join("config.json"), json!({ "schemaVersion": 2, "secret": secret() }).to_string()).unwrap();
        let asked: Arc<Mutex<Vec<Value>>> = Arc::default();
        let stop = Arc::new(AtomicBool::new(false));
        let plugin = thread::spawn({
            let (asked, stop) = (asked.clone(), stop.clone());
            move || {
                while !stop.load(Ordering::Relaxed) {
                    let mut waiting: Vec<_> = fs::read_dir(&requests)
                        .into_iter()
                        .flatten()
                        .flatten()
                        .map(|entry| entry.path())
                        .filter(|path| path.extension().is_some_and(|kind| kind == "json"))
                        .collect();
                    waiting.sort();
                    for path in waiting {
                        let Some(request) = fs::read_to_string(&path).ok().and_then(|text| serde_json::from_str::<Value>(&text).ok()) else {
                            continue;
                        };
                        let _ = fs::remove_file(&path);
                        asked.lock().unwrap().push(request.clone());
                        let id = request["id"].as_str().unwrap_or_default();
                        let reply = match answer(request["tool"].as_str().unwrap_or_default(), &request["arguments"]) {
                            Ok(Value::String(never)) if never == "never" => continue,
                            Ok(result) => json!({ "id": id, "ok": true, "result": result }),
                            Err(error) => json!({ "id": id, "ok": false, "error": error }),
                        };
                        fs::write(responses.join(format!("{id}.json")), reply.to_string()).unwrap();
                    }
                    thread::sleep(Duration::from_millis(5));
                }
            }
        });
        let files: Arc<FileServers> = Arc::default();
        let context = Context { folder, secret: None, files: Files::Any, web: Box::new(Shared(files.clone())), timeout: Duration::from_secs(20) };
        Self { context, asked, files, stop, plugin: Some(plugin) }
    }

    /// A plugin that answers API requests as `routes` says, from
    /// `METHOD path`: a body, or a status with a body. What it does not
    /// know is not found.
    fn discord(routes: impl Fn(&str, &Value, &Query) -> Option<Value> + Send + 'static) -> Self {
        Self::new(move |tool, arguments| {
            if tool != "api" {
                return Err(format!("unexpected {tool}"));
            }
            let whole = arguments["path"].as_str().unwrap_or_default();
            let path = whole.split_once('?').map_or(whole, |(path, _)| path);
            let route = format!("{} {path}", arguments["method"].as_str().unwrap_or_default());
            Ok(match routes(&route, arguments, &query_of(whole)) {
                None => json!({ "status": 404, "body": { "message": "Unknown", "code": 10003 } }),
                Some(answer) if answer["status"].is_u64() => answer,
                Some(body) => json!({ "status": 200, "body": body }),
            })
        })
    }

    /// What a tool answers an AI tool with, as data.
    fn result(&self, name: &str, arguments: Value) -> Result<Value, String> {
        call_tool(&self.context, name, &arguments).map(|answer| answer["structuredContent"].clone())
    }

    fn asked(&self) -> Vec<Value> {
        self.asked.lock().unwrap().clone()
    }

    /// The API requests made, in order.
    fn api_calls(&self) -> Vec<Value> {
        self.asked().iter().filter(|request| request["tool"] == "api").map(|request| request["arguments"].clone()).collect()
    }

    fn left_in(&self, folder: &str) -> usize {
        fs::read_dir(self.context.folder.join(folder)).map_or(0, Iterator::count)
    }
}

impl Drop for Stand {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(plugin) = self.plugin.take() {
            let _ = plugin.join();
        }
        let _ = fs::remove_dir_all(&self.context.folder);
    }
}

fn refused(result: Result<Value, String>) -> String {
    result.expect_err("the tool should have refused")
}

#[test]
fn a_request_carries_the_secret_and_is_answered_once() {
    let stand = Stand::new(|tool, _| Ok(json!({ "plugin": "0.4.0", "signed_in": false, "allowed": {}, "tool": tool })));
    let status = stand.context.bridge("status", json!({})).unwrap();
    assert_eq!(status["tool"], "status");
    let asked = stand.asked();
    assert_eq!(asked.len(), 1);
    assert_eq!(asked[0]["secret"], secret());
    let id = asked[0]["id"].as_str().unwrap();
    assert!(id.len() == 36 && id.bytes().all(|byte| byte.is_ascii_hexdigit() || byte == b'-'), "{id}");
    assert!((asked[0]["createdAt"].as_i64().unwrap() - time::now()).abs() < 5000);
    assert_eq!((stand.left_in("requests"), stand.left_in("responses")), (0, 0));
}

#[test]
fn a_refusal_is_the_tools_error_and_silence_is_explained() {
    let stand = Stand::new(|tool, _| if tool == "api" { Err("The user has \"Send messages\" switched off".to_owned()) } else { Ok(json!("never")) });
    assert!(stand.context.bridge("api", json!({})).unwrap_err().contains("Send messages"));
    assert!(stand.context.bridge_within("status", json!({}), Duration::from_millis(150)).unwrap_err().contains("not running"));
    assert_eq!(stand.left_in("requests"), 0);
    // Before the plugin first ran there is no secret to ask it with.
    let nowhere = Context {
        folder: stand.context.folder.join("nowhere"),
        secret: None,
        files: Files::Any,
        web: Box::new(Shared(Arc::default())),
        timeout: Duration::from_secs(1),
    };
    assert!(nowhere.bridge("status", json!({})).unwrap_err().contains("has not run yet"));
}

#[test]
fn what_discord_refuses_is_said_with_its_reason() {
    let stand = Stand::discord(|route, _, _| match route {
        "GET /channels/5" => Some(json!({ "status": 403, "body": { "message": "Missing Access", "code": 50001 } })),
        "POST /invites/abc" => Some(json!({ "status": 400, "body": { "captcha_key": ["captcha-required"] } })),
        _ => None,
    });
    let missing = stand.context.get("/channels/5", &[]).unwrap_err();
    assert!(missing.contains("HTTP 403") && missing.contains("Missing Access") && missing.contains("50001"), "{missing}");
    assert!(stand.context.discord("POST", "/invites/abc", &[], Some(json!({}))).unwrap_err().contains("captcha"));
    assert!(stand.context.get("/nothing", &[]).unwrap_err().contains("HTTP 404"));
}

#[test]
fn arguments_are_checked_before_anything_is_asked() {
    let stand = Stand::discord(|_, _, _| Some(json!({})));
    assert!(refused(stand.result("discord_get_channel", json!({ "channel_id": "5/../../users/@me" }))).contains("must be an ID"));
    assert_eq!(refused(stand.result("discord_get_channel", json!({}))), "channel_id is needed.");
    assert!(refused(stand.result("discord_get_channel", json!({ "channel_id": CHANNEL, "extra": 1 }))).contains("no argument extra"));
    assert!(refused(stand.result("discord_read_messages", json!({ "channel_id": CHANNEL, "limit": 101 }))).contains("at most 100"));
    assert!(refused(stand.result("discord_api_request", json!({ "path": "users/@me" }))).contains("starts with /"));
    assert_eq!(refused(stand.result("discord_nothing", json!({}))), "Unknown tool: discord_nothing");
    assert!(stand.asked().is_empty());
}

fn message_id(index: usize) -> String {
    (100_000_000_000_001_000 + index as u64).to_string()
}

#[test]
fn messages_are_read_oldest_first_in_pages() {
    let all: Vec<Value> = (0..250)
        .map(|index| json!({ "id": message_id(index), "channel_id": CHANNEL, "type": 0, "content": format!("m{index}"), "author": { "id": "7", "username": "ann" } }))
        .collect();
    let messages = format!("GET /channels/{CHANNEL}/messages");
    let stand = Stand::discord(move |route, _, query| {
        if route != messages {
            return None;
        }
        let limit: usize = value(query, "limit")?.parse().ok()?;
        let number = |message: &Value| message["id"].as_str().and_then(|id| id.parse::<u64>().ok()).unwrap_or(0);
        let bound = |name: &str| value(query, name).and_then(|id| id.parse::<u64>().ok());
        let page: Vec<Value> = match bound("after") {
            Some(after) => {
                let mut oldest: Vec<Value> = all.iter().filter(|message| number(message) > after).take(limit).cloned().collect();
                oldest.reverse();
                oldest
            }
            None => {
                let before = bound("before").unwrap_or(u64::MAX);
                let up_to: Vec<&Value> = all.iter().filter(|message| number(message) < before).collect();
                up_to.iter().rev().take(limit).map(|message| (*message).clone()).collect()
            }
        };
        Some(Value::Array(page))
    });
    let contents = |read: &Value| -> Vec<String> { json::items(&read["messages"]).iter().map(|message| message["content"].as_str().unwrap().to_owned()).collect() };

    let newest = stand.result("discord_read_messages", json!({ "channel_id": CHANNEL, "limit": 3 })).unwrap();
    assert_eq!(contents(&newest), ["m247", "m248", "m249"]);

    let many = stand.result("discord_bulk_read_messages", json!({ "channel_id": CHANNEL, "limit": 230 })).unwrap();
    assert_eq!(many["count"], 230);
    assert_eq!((contents(&many)[0].as_str(), contents(&many)[229].as_str()), ("m20", "m249"));
    assert_eq!(stand.api_calls().len(), 4);

    // Between two messages: paged forward from the first, stopped at the second.
    let between = stand
        .result("discord_bulk_read_messages", json!({ "channel_id": CHANNEL, "after": message_id(9), "before": message_id(125), "limit": 1000 }))
        .unwrap();
    assert_eq!(between["count"], 115);
    assert_eq!((contents(&between)[0].as_str(), contents(&between)[114].as_str()), ("m10", "m124"));

    // One channel that cannot be read does not lose the other.
    let several = stand.result("discord_bulk_read_messages", json!({ "channel_ids": [CHANNEL, OTHER], "limit": 2 })).unwrap();
    assert_eq!(several["channels"][0]["count"], 2);
    assert!(several["channels"][1]["error"].as_str().unwrap().contains("404"));
    assert!(refused(stand.result("discord_bulk_read_messages", json!({}))).contains("Give channel_id"));
}

#[test]
fn a_message_is_sent_with_its_reply_files_and_no_surprise() {
    let (slots, messages) = (format!("POST /channels/{CHANNEL}/attachments"), format!("POST /channels/{CHANNEL}/messages"));
    let stand = Stand::discord(move |route, asked, _| {
        if route == slots {
            let attachments: Vec<Value> = json::items(&asked["body"]["files"])
                .iter()
                .map(|file| {
                    let name = file["filename"].as_str().unwrap();
                    json!({ "id": file["id"], "upload_url": format!("https://uploads.example/{name}"), "upload_filename": format!("up/{name}") })
                })
                .collect();
            return Some(json!({ "attachments": attachments }));
        }
        (route == messages).then(|| {
            json!({ "id": "99", "channel_id": CHANNEL, "type": 0, "content": asked["body"]["content"], "author": { "id": "7", "username": "me" }, "attachments": [] })
        })
    });
    let file = stand.context.folder.join("note.txt");
    fs::write(&file, "hello").unwrap();
    let file = file.to_string_lossy().into_owned();

    let sent = stand
        .result(
            "discord_send_message",
            json!({ "channel_id": CHANNEL, "content": "hi", "reply_to_message_id": MESSAGE, "files": [file], "spoiler_files": true, "silent": true }),
        )
        .unwrap();
    assert_eq!(sent["id"], "99");
    let calls = stand.api_calls();
    assert_eq!(calls[0]["body"]["files"], json!([{ "filename": "SPOILER_note.txt", "file_size": 5, "id": "0" }]));
    assert_eq!(*stand.files.puts.lock().unwrap(), [("https://uploads.example/SPOILER_note.txt".to_owned(), 5)]);
    let body = &calls[1]["body"];
    assert_eq!(body["content"], "hi");
    assert_eq!(body["flags"], 4096);
    assert_eq!(body["message_reference"], json!({ "message_id": MESSAGE, "channel_id": CHANNEL, "fail_if_not_exists": false }));
    assert_eq!(body["allowed_mentions"]["replied_user"], false);
    assert_eq!(body["attachments"], json!([{ "id": "0", "filename": "SPOILER_note.txt", "uploaded_filename": "up/SPOILER_note.txt" }]));
    let nonce = body["nonce"].as_str().unwrap();
    assert!((17..=20).contains(&nonce.len()) && nonce.bytes().all(|byte| byte.is_ascii_digit()), "{nonce}");

    assert!(refused(stand.result("discord_send_message", json!({ "channel_id": CHANNEL }))).contains("needs content"));
    let missing = stand.context.folder.join("missing").to_string_lossy().into_owned();
    assert!(refused(stand.result("discord_send_message", json!({ "channel_id": CHANNEL, "files": [missing] }))).contains("no file"));
    // Neither asked Discord for anything.
    assert_eq!(stand.api_calls().len(), 2);
}

#[test]
fn an_agent_not_let_at_this_computers_files_sends_only_what_it_downloaded() {
    let (slots, messages) = (format!("POST /channels/{CHANNEL}/attachments"), format!("POST /channels/{CHANNEL}/messages"));
    let mut stand = Stand::discord(move |route, asked, _| {
        if route == slots {
            let attachments: Vec<Value> = json::items(&asked["body"]["files"])
                .iter()
                .map(|file| json!({ "id": file["id"], "upload_url": "https://uploads.example/f", "upload_filename": "up/f" }))
                .collect();
            return Some(json!({ "attachments": attachments }));
        }
        (route == messages).then(|| json!({ "id": "99", "channel_id": CHANNEL, "type": 0, "author": { "id": "7" }, "attachments": [] }))
    });
    stand.context.files = Files::Downloads;
    let elsewhere = stand.context.folder.join("note.txt");
    fs::write(&elsewhere, "hello").unwrap();
    let downloads = stand.context.folder.join("downloads");
    fs::create_dir_all(&downloads).unwrap();
    let downloaded = downloads.join("1-000001-c.png");
    fs::write(&downloaded, [1, 2, 3]).unwrap();
    let send = |file: &std::path::Path| {
        stand.result("discord_send_message", json!({ "channel_id": CHANNEL, "files": [file.to_string_lossy()] }))
    };
    assert!(refused(send(&elsewhere)).contains("not let this agent at the files"));
    // Nor by a way out of the downloads folder.
    assert!(refused(send(&downloads.join("..").join("note.txt"))).contains("not let this agent at the files"));
    let image = stand.context.folder.join("e.png");
    fs::write(&image, [1, 2, 3]).unwrap();
    let emoji = stand.result("discord_manage_emoji", json!({ "server_id": SERVER, "name": "x", "file": image.to_string_lossy() }));
    assert!(refused(emoji).contains("not let this agent at the files"));
    assert!(stand.api_calls().is_empty(), "nothing was asked of Discord");
    assert_eq!(send(&downloaded).unwrap()["id"], "99");
}

#[test]
fn a_secret_given_is_asked_with_in_place_of_the_folders() {
    let mut stand = Stand::new(|_, _| Ok(json!({ "plugin": "0.5.0" })));
    stand.context.secret = Some("g".repeat(64));
    assert_eq!(stand.context.bridge("status", json!({})).unwrap()["plugin"], "0.5.0");
    assert_eq!(stand.asked()[0]["secret"], "g".repeat(64));
    // With none given, the folder's.
    stand.context.secret = None;
    stand.context.bridge("status", json!({})).unwrap();
    assert_eq!(stand.asked()[1]["secret"], secret());
}

#[test]
fn only_discords_own_files_are_downloaded() {
    let messages = format!("GET /channels/{CHANNEL}/messages");
    let stand = Stand::discord(move |route, _, _| {
        (route == messages).then(|| {
            let file = json!({ "id": "1", "filename": "a b/..\\c.png", "size": 3, "url": "https://cdn.discordapp.com/attachments/5/1/c.png?ex=1" });
            json!([{ "id": MESSAGE, "channel_id": CHANNEL, "attachments": [file] }])
        })
    });
    for elsewhere in [
        "https://example.com/a.png",
        "http://cdn.discordapp.com/a.png",
        "file:///C:/Windows/win.ini",
        "https://cdn.discordapp.com.example.com/a.png",
        "https://cdn.discordapp.com:8443/a.png",
    ] {
        assert!(refused(stand.result("discord_download_attachment", json!({ "url": elsewhere }))).contains("Discord's own servers"), "{elsewhere}");
    }
    assert!(refused(stand.result("discord_download_attachment", json!({ "url": "not a link" }))).contains("not a link"));
    assert!(refused(stand.result("discord_download_attachment", json!({}))).contains("Give url"));

    let fetched = call_tool(&stand.context, "discord_download_attachment", &json!({ "channel_id": CHANNEL, "message_id": MESSAGE })).unwrap();
    let download = &fetched["structuredContent"]["download"];
    assert_eq!(download["size"], 3);
    let path = std::path::PathBuf::from(download["path"].as_str().unwrap());
    assert_eq!(path.parent().unwrap(), stand.context.folder.join("downloads"));
    assert!(path.file_name().unwrap().to_string_lossy().ends_with("-a_b___c.png"), "{}", path.display());
    assert_eq!(fs::read(&path).unwrap(), [1, 2, 3]);
    assert_eq!(fetched["content"][1], json!({ "type": "image", "data": "AQID", "mimeType": "image/png" }));
    assert!(refused(stand.result("discord_download_attachment", json!({ "channel_id": CHANNEL, "message_id": MESSAGE, "index": 1 }))).contains("1 attachment(s)"));
}

#[cfg(windows)]
#[test]
fn a_file_too_large_or_of_another_kind_is_linked_to() {
    use crate::file_content;
    let linked = file_content(&json!({
        "attachment": { "filename": "notes.zip" },
        "download": { "path": "C:\\Users\\someone\\a b.zip", "size": 10, "content_type": "application/zip; charset=binary" },
    }));
    assert_eq!(
        linked,
        Some(json!({ "type": "resource_link", "name": "notes.zip", "uri": "file:///C:/Users/someone/a%20b.zip", "mimeType": "application/zip", "size": 10 }))
    );
    assert_eq!(file_content(&json!({ "pins": [] })), None);
}

#[test]
fn search_goes_to_the_server_or_the_conversation_and_waits_for_the_index() {
    let tries = AtomicUsize::new(0);
    let stand = Stand::discord(move |route, _, _| {
        if route == format!("GET /channels/{CHANNEL}") {
            Some(json!({ "id": CHANNEL, "type": 0, "guild_id": SERVER }))
        } else if route == format!("GET /channels/{OTHER}") {
            Some(json!({ "id": OTHER, "type": 1 }))
        } else if route == format!("GET /guilds/{SERVER}/messages/search") {
            // The first time, Discord is still indexing.
            Some(if tries.fetch_add(1, Ordering::Relaxed) == 0 {
                json!({ "status": 202, "body": { "retry_after": 0.01, "code": 110000 } })
            } else {
                let around = json!([{ "id": "1", "channel_id": CHANNEL, "content": "before" }, { "id": "2", "channel_id": CHANNEL, "content": "found", "hit": true }]);
                json!({ "total_results": 1, "messages": [around] })
            })
        } else if route == format!("GET /channels/{OTHER}/messages/search") {
            Some(json!({ "total_results": 0, "messages": [] }))
        } else {
            None
        }
    });
    let found = stand
        .result(
            "discord_search_messages",
            json!({ "channel_id": CHANNEL, "content": "found", "author_ids": [A, B], "has": ["image"], "after_date": "2020-01-01" }),
        )
        .unwrap();
    assert_eq!(found["total"], 1);
    assert_eq!(found["messages"].as_array().unwrap().len(), 1);
    assert_eq!(found["messages"][0]["content"], "found");
    let asked = query_of(stand.api_calls().last().unwrap()["path"].as_str().unwrap());
    assert_eq!(values(&asked, "author_id"), [A, B]);
    assert_eq!(values(&asked, "channel_id"), [CHANNEL]);
    assert_eq!(value(&asked, "has"), Some("image"));
    assert_eq!(value(&asked, "min_id"), Some(time::snowflake_at("2020-01-01").unwrap().as_str()));
    assert_eq!(value(&asked, "content"), Some("found"));

    let nothing = stand.result("discord_search_messages", json!({ "channel_id": OTHER, "content": "x" })).unwrap();
    assert_eq!(nothing, json!({ "total": 0, "messages": [] }));
    assert!(refused(stand.result("discord_search_messages", json!({ "content": "x" }))).contains("server_id"));
    assert!(refused(stand.result("discord_search_messages", json!({ "server_id": SERVER, "after_date": "soon" }))).contains("not a date"));
}

// --- the server bar

/// Settings as Discord stores them: other fields around the folders.
fn settings(folders: &[u8]) -> String {
    json::base64(&proto::write(&[Field::bytes(1, vec![8, 1]), Field::bytes(proto::FOLDERS_FIELD, folders.to_vec()), Field::varint(15, 7)]))
}

/// An account in four servers whose bar is stored as `folders`, and the
/// settings it was sent to save.
fn bar_is(folders: Vec<u8>) -> (Stand, Arc<Mutex<Vec<String>>>) {
    let patched: Arc<Mutex<Vec<String>>> = Arc::default();
    let saved = patched.clone();
    let servers: Vec<Value> = [A, B, C, D].iter().enumerate().map(|(index, id)| json!({ "id": id, "name": format!("S{index}") })).collect();
    let stand = Stand::discord(move |route, asked, _| match route {
        "GET /users/@me/settings-proto/1" => Some(json!({ "settings": settings(&folders) })),
        "GET /users/@me/guilds" => Some(Value::Array(servers.clone())),
        "PATCH /users/@me/settings-proto/1" => {
            saved.lock().unwrap().push(asked["body"]["settings"].as_str().unwrap().to_owned());
            Some(json!({ "settings": asked["body"]["settings"] }))
        }
        _ => None,
    });
    (stand, patched)
}

/// The bar after `tool` ran on the usual one: read back out of the one
/// change it sent.
fn bar_after(tool: &str, arguments: Value) -> (proto::Bar, Value) {
    let (stand, patched) = bar_is(proto::tests::bar());
    let answer = stand.result(tool, arguments).unwrap();
    let patched = patched.lock().unwrap();
    assert_eq!(patched.len(), 1, "{tool}");
    let fields = proto::read(&json::from_base64(&patched[0]).unwrap()).unwrap();
    // Only the folders are sent: the rest of the settings is not touched.
    assert_eq!(fields.len(), 1);
    assert_eq!(fields[0].field, proto::FOLDERS_FIELD);
    let Wire::Bytes(folders) = &fields[0].value else { panic!("the folders are a message") };
    (proto::folders_read(folders).unwrap(), answer)
}

/// The folder ID and the servers of each entry.
fn places(bar: &proto::Bar) -> Vec<(Option<&str>, Vec<&str>)> {
    bar.entries.iter().map(|entry| (entry.id.as_deref(), entry.guild_ids.iter().map(String::as_str).collect())).collect()
}

#[test]
fn the_server_bar_is_listed_without_changing_it() {
    let (stand, patched) = bar_is(proto::tests::bar());
    let listed = stand.result("discord_list_server_folders", json!({})).unwrap();
    assert_eq!(listed["can_change"], true);
    assert_eq!(
        listed["server_bar"],
        json!([
            { "kind": "server", "id": D, "name": "S3" },
            { "kind": "server", "id": A, "name": "S0" },
            { "kind": "folder", "folder_id": "77", "name": "Games", "color": "#ff0000", "servers": [{ "id": B, "name": "S1" }, { "id": C, "name": "S2" }] },
        ])
    );
    assert!(stand.api_calls().iter().all(|call| call["method"] == "GET"));
    assert!(patched.lock().unwrap().is_empty());
}

#[test]
fn folders_are_made_renamed_filled_emptied_and_removed() {
    let (bar, made) = bar_after("discord_create_server_folder", json!({ "name": "New", "guild_ids": [A, C], "color": "#00ff00" }));
    let names: Vec<Option<&str>> = bar.entries.iter().map(|entry| entry.name.as_deref()).collect();
    assert_eq!(names, [None, Some("New"), Some("Games")]);
    assert_eq!(places(&bar).iter().map(|(_, servers)| servers.clone()).collect::<Vec<_>>(), [vec![D], vec![A, C], vec![B]]);
    assert_eq!(bar.entries[1].color, Some(0x00ff00));
    assert!(bar.entries[1].id.as_deref().unwrap().parse::<u64>().unwrap() > 0);
    assert_eq!(bar.positions.as_deref(), Some([D, A, C, B].map(str::to_owned).as_slice()));
    assert_eq!(made["server_bar"][1]["name"], "New");

    let (bar, _) = bar_after("discord_rename_server_folder", json!({ "folder_id": "77", "name": "Play" }));
    assert_eq!(bar.entries.iter().map(|entry| entry.name.as_deref()).collect::<Vec<_>>(), [None, None, Some("Play")]);
    assert_eq!(bar.entries[2].color, Some(0xff0000));

    let (bar, _) = bar_after("discord_move_servers", json!({ "guild_ids": [A], "folder_id": "77", "position": 0 }));
    assert_eq!(places(&bar), [(None, vec![D]), (Some("77"), vec![A, B, C])]);

    let (bar, _) = bar_after("discord_move_servers", json!({ "guild_ids": [C] }));
    assert_eq!(places(&bar), [(None, vec![D]), (None, vec![A]), (Some("77"), vec![B]), (None, vec![C])]);

    // A folder left empty goes.
    let loose = [(None, vec![D]), (None, vec![A]), (None, vec![B]), (None, vec![C])];
    let (bar, _) = bar_after("discord_move_servers", json!({ "guild_ids": [B, C] }));
    assert_eq!(places(&bar), loose);

    let (bar, _) = bar_after("discord_reorder_server_folder", json!({ "folder_id": "77", "guild_ids": [C, B] }));
    assert_eq!(places(&bar)[2], (Some("77"), vec![C, B]));

    let (bar, _) = bar_after("discord_delete_server_folder", json!({ "folder_id": "77" }));
    assert_eq!(places(&bar), loose);

    let (bar, _) = bar_after("discord_move_server_bar_entry", json!({ "entry_id": "77", "position": 0 }));
    assert_eq!(places(&bar), [(Some("77"), vec![B, C]), (None, vec![D]), (None, vec![A])]);

    let (bar, _) = bar_after("discord_move_server_bar_entry", json!({ "entry_id": D, "position": 9 }));
    assert_eq!(places(&bar), [(None, vec![A]), (Some("77"), vec![B, C]), (None, vec![D])]);
}

#[test]
fn a_bar_that_cannot_be_changed_safely_is_left_alone() {
    let (stand, patched) = bar_is(proto::tests::bar());
    assert!(refused(stand.result("discord_reorder_server_folder", json!({ "folder_id": "77", "guild_ids": [B] }))).contains("exactly the folder's servers"));
    assert!(refused(stand.result("discord_rename_server_folder", json!({ "folder_id": "78", "name": "x" }))).contains("no folder 78"));
    assert!(refused(stand.result("discord_move_servers", json!({ "guild_ids": ["100000000000000009"], "folder_id": "77" }))).contains("not in server"));
    assert!(refused(stand.result("discord_move_server_bar_entry", json!({ "entry_id": B, "position": 0 }))).contains("no folder or loose server"));
    assert!(refused(stand.result("discord_create_server_folder", json!({ "name": "x", "guild_ids": [A], "color": "green" }))).contains("#rrggbb"));
    assert!(patched.lock().unwrap().is_empty());
    drop(stand);

    // Stored another way than this code writes it: read, never written.
    let odd = proto::write(&[
        Field::wrapped(1, &[Field { field: 1, wire: 1, value: Wire::Bytes(fixed(&[A])) }, Field::varint(9, 1)]),
        Field::wrapped(1, &[Field::bytes(1, fixed(&[B])), Field::wrapped(2, &[Field::varint(1, 5)])]),
    ]);
    let (stand, patched) = bar_is(odd);
    let listed = stand.result("discord_list_server_folders", json!({})).unwrap();
    assert_eq!(listed["can_change"], false);
    assert_eq!(listed["server_bar"].as_array().unwrap().len(), 4);
    assert!(refused(stand.result("discord_rename_server_folder", json!({ "folder_id": "5", "name": "x" }))).contains("does not recognise"));
    assert!(patched.lock().unwrap().is_empty());
}

#[test]
fn events_are_waited_for_through_a_subscription() {
    let stand = Stand::new(|tool, asked| match tool {
        "subscribe" => Ok(json!({ "subscription": "4", "events": asked["events"] })),
        "unsubscribe" => Ok(json!({ "removed": 1 })),
        "wait" => Ok(json!({ "timed_out": false, "dropped": 2, "more": 0, "events": [
            { "event": "message_create", "channel": CHANNEL, "user": "7", "message": "9", "text": "hi",
              "data": { "id": "9", "channel_id": CHANNEL, "type": 0, "content": "hi", "author": { "id": "7", "username": "ann" } } },
            { "event": "message_delete", "channel": CHANNEL, "message": "8", "previous": "gone", "data": { "id": "8" } },
            { "event": "typing_start", "channel": CHANNEL, "user": "7", "data": { "user_id": "7" } },
        ] })),
        other => Err(format!("unexpected {other}")),
    });
    let heard = stand.result("discord_wait_for_message", json!({ "channel_id": CHANNEL, "timeout_seconds": 5 })).unwrap();
    let asked = stand.asked();
    assert_eq!(asked.iter().map(|request| request["tool"].as_str().unwrap()).collect::<Vec<_>>(), ["subscribe", "wait", "unsubscribe"]);
    assert_eq!(asked[0]["arguments"], json!({ "events": ["message_create"], "channels": [CHANNEL] }));
    assert_eq!(asked[1]["arguments"], json!({ "subscription": "4", "timeout_ms": 5000, "limit": 50 }));
    assert_eq!(asked[2]["arguments"], json!({ "subscription": "4" }));
    assert_eq!(heard["timed_out"], false);
    assert_eq!(heard["missed"], 2);
    assert!(heard.get("more_waiting").is_none());
    assert_eq!(heard["events"][0]["message"]["content"], "hi");
    assert_eq!(heard["events"][1], json!({ "event": "message_delete", "channel_id": CHANNEL, "message_id": "8", "previous": "gone" }));
    assert_eq!(heard["events"][2]["data"], json!({ "user_id": "7" }));
    assert!(refused(stand.result("discord_wait_for_message", json!({}))).contains("Give subscription_id or channel_id"));
}

#[test]
fn an_answer_too_large_to_return_says_so() {
    let stand = Stand::discord(|_, _, _| {
        Some(Value::Array((1..=100).map(|index| json!({ "id": index.to_string(), "channel_id": CHANNEL, "content": "x".repeat(12_000) })).collect()))
    });
    assert!(refused(stand.result("discord_read_messages", json!({ "channel_id": CHANNEL, "limit": 100 }))).contains("too much to return"));
}

#[test]
fn the_server_speaks_mcp() {
    let stand = Stand::new(|tool, _| match tool {
        "status" => Ok(json!({ "plugin": "0.4.0", "signed_in": false, "allowed": { "read": false } })),
        _ => Err("no".to_owned()),
    });
    let said = [
        json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize", "params": { "protocolVersion": "2025-03-26" } }).to_string(),
        json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }).to_string(),
        String::new(),
        json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/list" }).to_string(),
        json!({ "jsonrpc": "2.0", "id": 3, "method": "tools/call", "params": { "name": "discord_connection_status", "arguments": {} } }).to_string(),
        json!({ "jsonrpc": "2.0", "id": 4, "method": "tools/call", "params": { "name": "discord_notify", "arguments": { "title": "x" } } }).to_string(),
        json!({ "jsonrpc": "2.0", "id": 5, "method": "tools/call", "params": { "name": "nope" } }).to_string(),
        json!({ "jsonrpc": "2.0", "id": 6, "method": "nope" }).to_string(),
        "{not json".to_owned(),
        json!({ "jsonrpc": "2.0", "id": 7, "method": "ping" }).to_string(),
        json!({ "id": 8, "method": "ping" }).to_string(),
        json!({ "jsonrpc": "2.0", "id": 9, "method": "tools/call", "params": { "name": "discord_get_channel", "arguments": { "channel_id": "12" } } }).to_string(),
        json!({ "jsonrpc": "2.0", "id": 10, "method": "initialize" }).to_string(),
    ]
    .join("\n");
    let answers: Mutex<Vec<Value>> = Mutex::default();
    serve(std::io::Cursor::new(said), &stand.context, &|line| {
        // One answer on one line.
        assert!(!line.contains('\n'));
        answers.lock().unwrap().push(serde_json::from_str(&line).unwrap());
    });
    let answers = answers.into_inner().unwrap();
    assert_eq!(answers.len(), 11);
    assert!(answers.iter().all(|answer| answer["jsonrpc"] == "2.0"));
    // Tools answer when they are done, in any order.
    let to = |id: u64| answers.iter().find(|answer| answer["id"] == id).unwrap_or_else(|| panic!("no answer to {id}"));

    let hello = &to(1)["result"];
    assert_eq!(hello["serverInfo"], json!({ "name": "discord-mcp", "version": VERSION }));
    assert_eq!(hello["protocolVersion"], "2025-03-26");
    assert!(hello["instructions"].as_str().unwrap().len() > 100);
    assert_eq!(hello["capabilities"]["tools"]["listChanged"], false);
    assert_eq!(to(10)["result"]["protocolVersion"], "2025-06-18");

    let listed = to(2)["result"]["tools"].as_array().unwrap();
    assert_eq!(listed.len(), 100);
    assert!(listed.iter().all(|tool| tool["name"].is_string() && tool["description"].is_string() && tool["inputSchema"]["type"] == "object"));

    let status = &to(3)["result"];
    assert_eq!(status["structuredContent"]["signed_in"], false);
    assert_eq!(status["structuredContent"]["server"], VERSION);
    assert_eq!(status["content"][0]["type"], "text");
    assert!(status["content"][0]["text"].as_str().unwrap().contains("\n \"signed_in\": false"));

    assert_eq!(to(4)["result"], json!({ "isError": true, "content": [{ "type": "text", "text": "no" }] }));
    assert_eq!(to(5)["error"]["code"], -32602);
    assert_eq!(to(6)["error"]["code"], -32601);
    assert_eq!(to(7)["result"], json!({}));
    assert_eq!(to(8)["error"]["code"], -32600);
    assert_eq!(to(9)["result"]["isError"], true);
    assert!(to(9)["result"]["content"][0]["text"].as_str().unwrap().contains("must be an ID"));
    let unread = answers.iter().find(|answer| answer["id"].is_null()).unwrap();
    assert_eq!(unread["error"], json!({ "code": -32700, "message": "Parse error" }));
}
