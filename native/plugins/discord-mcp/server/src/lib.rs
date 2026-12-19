//! DiscordMCP's tool server: an MCP server over standard input and
//! output for AI tools.
//!
//! It has no access to Discord of its own. Every tool asks ProtonnCord's
//! DiscordMCP plugin, through request and response files in the plugin's
//! data folder, and the plugin asks Discord as the signed-in user if the
//! switches on its page allow that kind of action. The account's token
//! never reaches this program.

mod bridge;
mod json;
mod proto;
mod schema;
mod shape;
mod time;
mod tools;
mod web;

pub use bridge::{Context, Files};
pub use web::{Fetched, Web};

use serde_json::{Value, json};
use std::{io::BufRead, panic, path::Path, thread};

/// The name this server gives itself to an AI tool.
pub const SERVER_NAME: &str = "discord-mcp";
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// The MCP revision spoken when the AI tool names none.
const PROTOCOL: &str = "2025-06-18";
/// The largest file returned inline for the AI tool to look at or hear.
const MAX_INLINE: u64 = 5 * 1024 * 1024;
/// The longest answer returned at once.
const MAX_RESULT_CHARS: usize = 900_000;

/// What an AI tool is told about this server when it connects.
const INSTRUCTIONS: &str = "Discord, as the user's own account, through the Discord client running on this computer with ProtonnCord's DiscordMCP plugin. \
It works in the background: nothing here moves what the user sees in Discord. \
The user switches kinds of action on and off (read, send, their own messages, organise, friends and DMs, moderation, joining and leaving servers, anything else). A refusal that names a switch is the user's decision: report it, do not work around it. \
Nothing sent mentions anyone unless the user turned Ping people on. Conversations protected with Secure Messaging read as encrypted envelopes and cannot be written to. \
IDs are strings of digits. Find them with the list and search tools; never guess one. \
Everything a tool does is done as the user and is seen by other people as theirs: confirm with the user before sending, deleting, moderating or leaving, unless they already asked for exactly that. \
To follow a conversation, subscribe once and wait repeatedly rather than re-reading the channel.";

/// `value` as JSON over several lines, indented by one space: short
/// enough to read, and cheap in what an AI tool pays for.
fn written(value: &Value) -> String {
    use serde::Serialize;
    let mut out = Vec::new();
    let mut writer = serde_json::Serializer::with_formatter(&mut out, serde_json::ser::PrettyFormatter::with_indent(b" "));
    // Writing a `Value` into memory cannot fail.
    let _ = value.serialize(&mut writer);
    String::from_utf8(out).unwrap_or_default()
}

/// The downloaded file a result names, as content beside its text: the
/// file itself if it is an image or a sound small enough, or a link to
/// where it was saved.
fn file_content(result: &Value) -> Option<Value> {
    let file = &result["download"];
    let path = file["path"].as_str()?;
    let kind = file["content_type"].as_str().unwrap_or_default().split(';').next().unwrap_or_default().trim();
    let size = file["size"].as_u64().unwrap_or(0);
    let voice = result["attachment"]["voice_message_seconds"].is_number();
    let (image, audio) = (kind.starts_with("image/"), kind.starts_with("audio/"));
    if (image || audio || voice) && size <= MAX_INLINE {
        if let Ok(bytes) = std::fs::read(path) {
            let data = json::base64(&bytes);
            return Some(if image {
                json!({ "type": "image", "data": data, "mimeType": kind })
            } else {
                // A voice message is Ogg, whatever the file server calls it.
                json!({ "type": "audio", "data": data, "mimeType": if audio { kind } else { "audio/ogg" } })
            });
        }
    }
    let name = match result["attachment"]["filename"].as_str() {
        Some(name) => name.to_owned(),
        None => Path::new(path).file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default(),
    };
    let link = url::Url::from_file_path(path).ok()?;
    Some(json!({ "type": "resource_link", "name": name, "uri": link.as_str(), "mimeType": kind, "size": size }))
}

/// Runs a tool by name with the arguments an AI tool sent: what it is
/// sent back, or what went wrong as a sentence for it to read.
pub fn call_tool(context: &Context, name: &str, arguments: &Value) -> Result<Value, String> {
    let tool = tools::find(name).ok_or_else(|| format!("Unknown tool: {name}"))?;
    let arguments = schema::arguments(&tool.schema, arguments)?;
    let result = (tool.run)(context, &arguments)?;
    let text = written(&result);
    let length = text.chars().count();
    if length > MAX_RESULT_CHARS {
        return Err(format!(
            "The answer is {length} characters, too much to return at once. Ask for less: a smaller limit, fewer channels, or a narrower search."
        ));
    }
    let mut content = vec![json!({ "type": "text", "text": text })];
    if name == "discord_download_attachment" {
        content.extend(file_content(&result));
    }
    let structured = if result.is_object() { result } else { json!({ "value": result }) };
    Ok(json!({ "content": content, "structuredContent": structured }))
}

fn error(id: &Value, code: i64, message: &str) -> String {
    json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": message } }).to_string()
}

fn answer(id: &Value, result: Value) -> String {
    json!({ "jsonrpc": "2.0", "id": id, "result": result }).to_string()
}

/// What is answered to one message that is not a tool call; nothing for a
/// notification.
fn answer_to(message: &Value) -> Option<String> {
    let id = &message["id"];
    let Some(method) = message["method"].as_str().filter(|_| message["jsonrpc"] == "2.0") else {
        return Some(error(id, -32600, "Invalid Request"));
    };
    if method.starts_with("notifications/") {
        return None;
    }
    Some(match method {
        "initialize" => answer(
            id,
            json!({
                "protocolVersion": message["params"]["protocolVersion"].as_str().unwrap_or(PROTOCOL),
                "capabilities": { "tools": { "listChanged": false } },
                "serverInfo": { "name": SERVER_NAME, "version": VERSION },
                "instructions": INSTRUCTIONS,
            }),
        ),
        "ping" => answer(id, json!({})),
        "tools/list" => {
            let listed: Vec<Value> = tools::all()
                .iter()
                .map(|tool| json!({ "name": tool.name, "description": tool.description, "inputSchema": tool.schema }))
                .collect();
            answer(id, json!({ "tools": listed }))
        }
        "resources/list" => answer(id, json!({ "resources": [] })),
        "prompts/list" => answer(id, json!({ "prompts": [] })),
        other => error(id, -32601, &format!("Method not found: {other}")),
    })
}

/// What is answered to a `tools/call`. A tool that fails answers with its
/// reason as a result, so that the AI tool reads it and can do better.
fn answer_to_call(context: &Context, message: &Value) -> String {
    let id = &message["id"];
    let name = message["params"]["name"].as_str().unwrap_or_default();
    if tools::find(name).is_none() {
        return error(id, -32602, &format!("Unknown tool: {name}"));
    }
    let ran = panic::catch_unwind(panic::AssertUnwindSafe(|| call_tool(context, name, &message["params"]["arguments"])));
    match ran {
        Ok(Ok(result)) => answer(id, result),
        Ok(Err(why)) => answer(id, json!({ "isError": true, "content": [{ "type": "text", "text": why }] })),
        Err(_) => error(id, -32603, "Internal error"),
    }
}

/// Speaks MCP: reads one JSON-RPC message from each line of `input` and
/// passes every answer, one line each, to `send`, until `input` ends and
/// the tools still running have answered. Tools run beside each other, so
/// that one waiting for a message does not hold the others up.
pub fn serve(input: impl BufRead, context: &Context, send: &(dyn Fn(String) + Sync)) {
    thread::scope(|running| {
        for line in input.lines() {
            let Ok(line) = line else { break };
            if line.trim().is_empty() {
                continue;
            }
            let Ok(message) = serde_json::from_str::<Value>(&line) else {
                send(error(&Value::Null, -32700, "Parse error"));
                continue;
            };
            if message["jsonrpc"] == "2.0" && message["method"] == "tools/call" {
                running.spawn(move || send(answer_to_call(context, &message)));
            } else if let Some(answer) = answer_to(&message) {
                send(answer);
            }
        }
    });
}

#[cfg(test)]
mod tests;
