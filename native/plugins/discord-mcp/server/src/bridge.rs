//! The way to the plugin. This program has no access to Discord of its
//! own: every tool asks the plugin, through request and response files in
//! the plugin's data folder, and the plugin asks Discord as the signed-in
//! user if the switches on its page allow that kind of action. The
//! account's token never reaches this program.

use crate::{json::{self}, time, web::Web};
use serde_json::{Value, json};
use std::{
    fs,
    path::{Path, PathBuf},
    thread,
    time::{Duration, Instant},
};

/// How long the plugin has to answer.
const TIMEOUT: Duration = Duration::from_secs(45);
/// How often its answer is looked for.
const POLL: Duration = Duration::from_millis(25);
/// The plugin's ID, which names its folders.
const PLUGIN: &str = "protonncord.discord-mcp";

/// Which files of this PC may be sent.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Files {
    Any,
    /// Only those this program downloaded: for an agent not let at the
    /// files of this PC.
    Downloads,
}

/// What a tool works with: the folder it reaches the plugin through, the
/// secret it asks with if the plugin gave one, which files it may send,
/// and the way it reaches Discord's file servers.
pub struct Context {
    pub folder: PathBuf,
    /// The secret the plugin that started this program gave it; `None`
    /// asks with the folder's own.
    pub secret: Option<String>,
    pub files: Files,
    pub web: Box<dyn Web>,
    /// How long the plugin has to answer a request.
    pub timeout: Duration,
}

/// The plugin's data folder: where `PROTONNCORD_DISCORD_MCP_DIR` says, or
/// beside the `plugins` folder this program is installed in, or in the
/// user's ProtonnCord folder.
fn folder() -> PathBuf {
    if let Some(told) = std::env::var_os("PROTONNCORD_DISCORD_MCP_DIR").filter(|told| !told.is_empty()) {
        return PathBuf::from(told);
    }
    // Installed as `<home>\plugins\<plugin>\<this program>`, with the
    // plugin's data in `<home>\data\<plugin>`.
    let beside = std::env::current_exe().ok().and_then(|program| {
        let home = program.parent()?.parent()?.parent()?;
        Some(home.join("data").join(PLUGIN)).filter(|folder| folder.join("config.json").is_file())
    });
    beside.unwrap_or_else(|| {
        let roaming = std::env::var_os("APPDATA").map_or_else(|| PathBuf::from("."), PathBuf::from);
        roaming.join("ProtonnCord").join("data").join(PLUGIN)
    })
}

fn read_json(path: &Path) -> Option<Value> {
    serde_json::from_str(&fs::read_to_string(path).ok()?).ok()
}

/// What Discord said no with, as a sentence.
pub fn refusal(status: u64, body: &Value) -> String {
    if !body["captcha_key"].is_null() {
        return "Discord wants a captcha solved for this. Do it in Discord yourself; a tool cannot.".to_owned();
    }
    let said = body.as_str().or_else(|| body["message"].as_str()).unwrap_or("no reason given");
    let code = if body["code"].is_null() { String::new() } else { format!(" [code {}]", body["code"]) };
    let errors = if body["errors"].is_null() {
        String::new()
    } else {
        format!(" {}", body["errors"].to_string().chars().take(600).collect::<String>())
    };
    let hint = match status {
        429 => format!(" Wait {} s and try again.", body["retry_after"].as_f64().unwrap_or(5.0).ceil()),
        403 => " The account lacks the permission there, or Discord blocks it for user accounts.".to_owned(),
        404 => " There is no such thing, or the account cannot see it.".to_owned(),
        401 => " Discord rejected the session; restart Discord.".to_owned(),
        _ => String::new(),
    };
    format!("Discord refused (HTTP {status}): {said}{code}.{errors}{hint}")
}

impl Context {
    /// The context of the program as an AI tool starts it: told by the
    /// plugin that had it started, as the Agents plugin does, the secret
    /// to ask with and that it sends only files it downloaded.
    pub fn standard() -> Self {
        let secret = std::env::var("PROTONNCORD_DISCORD_MCP_SECRET").ok().filter(|secret| secret.len() >= 32);
        let files = if std::env::var("PROTONNCORD_DISCORD_MCP_FILES").is_ok_and(|files| files == "downloads") {
            Files::Downloads
        } else {
            Files::Any
        };
        Self { folder: folder(), secret, files, web: Box::new(crate::web::Https), timeout: TIMEOUT }
    }

    /// Asks the plugin for one thing and waits for its answer.
    pub fn bridge(&self, tool: &str, arguments: Value) -> Result<Value, String> {
        self.bridge_within(tool, arguments, self.timeout)
    }

    /// [`Self::bridge`], waiting at most `timeout`.
    pub fn bridge_within(&self, tool: &str, arguments: Value, timeout: Duration) -> Result<Value, String> {
        let config = read_json(&self.folder.join("config.json"));
        let Some(secret) = self.secret.as_deref().or_else(|| config.as_ref().and_then(|config| config["secret"].as_str())) else {
            return Err(
                "DiscordMCP has not run yet: switch it on in Discord under ProtonnCord > Plugins > DiscordMCP, and allow its permissions."
                    .to_owned(),
            );
        };
        let id = time::request_id();
        let requests = self.folder.join("requests");
        let answer_path = self.folder.join("responses").join(format!("{id}.json"));
        let request_path = requests.join(format!("{}-{id}.json", time::now()));
        let told = |what: &str, error: std::io::Error| format!("DiscordMCP's folder cannot be {what} ({error}): {}", self.folder.display());
        fs::create_dir_all(&requests).map_err(|error| told("written to", error))?;
        // Written whole, then named: the plugin never reads half a request.
        let partial = requests.join(format!("{id}.tmp"));
        let request = json!({ "id": id, "secret": secret, "tool": tool, "arguments": arguments, "createdAt": time::now() });
        fs::write(&partial, request.to_string()).map_err(|error| told("written to", error))?;
        fs::rename(&partial, &request_path).map_err(|error| told("written to", error))?;
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            if let Some(answer) = read_json(&answer_path).filter(|answer| answer["id"] == id.as_str()) {
                let _ = fs::remove_file(&answer_path);
                if answer["ok"] == true {
                    return Ok(answer["result"].clone());
                }
                return Err(answer["error"].as_str().unwrap_or("DiscordMCP refused").to_owned());
            }
            thread::sleep(POLL);
        }
        let _ = fs::remove_file(&request_path);
        let _ = fs::remove_file(&answer_path);
        Err(match self.secret {
            Some(_) => "No answer from Discord: it is not running, or the plugin that started this program has stopped.",
            None => "No answer from Discord: it is not running, it has not finished starting, or DiscordMCP is switched off (ProtonnCord > Plugins > DiscordMCP).",
        }
        .to_owned())
    }

    /// One request to Discord's API as the user: its status and its body.
    pub fn raw(&self, method: &str, path: &str, query: &[(&str, Value)], body: Option<Value>) -> Result<(u64, Value), String> {
        let mut arguments = json!({ "method": method, "path": format!("{path}{}", json::query(query)) });
        if let Some(body) = body {
            arguments["body"] = body;
        }
        let answer = self.bridge("api", arguments)?;
        Ok((answer["status"].as_u64().unwrap_or(0), answer["body"].clone()))
    }

    /// A request whose answer is wanted: what Discord refused is an error.
    pub fn discord(&self, method: &str, path: &str, query: &[(&str, Value)], body: Option<Value>) -> Result<Value, String> {
        let (status, body) = self.raw(method, path, query, body)?;
        if status >= 400 {
            return Err(refusal(status, &body));
        }
        Ok(body)
    }

    /// `GET path`, wanting its answer.
    pub fn get(&self, path: &str, query: &[(&str, Value)]) -> Result<Value, String> {
        self.discord("GET", path, query, None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_refusal_says_what_discord_said_and_what_to_do() {
        let missing = refusal(403, &json!({"message": "Missing Access", "code": 50001}));
        assert_eq!(
            missing,
            "Discord refused (HTTP 403): Missing Access [code 50001]. The account lacks the permission there, or Discord blocks it for user accounts."
        );
        assert!(refusal(400, &json!({"captcha_key": ["captcha-required"]})).contains("captcha"));
        assert!(refusal(429, &json!({"message": "Slow down", "retry_after": 2.2})).ends_with("Wait 3 s and try again."));
        assert_eq!(refusal(500, &Value::Null), "Discord refused (HTTP 500): no reason given.");
        assert!(refusal(400, &json!({"message": "Invalid Form Body", "errors": {"name": {"_errors": [{"code": "BASE_TYPE_REQUIRED"}]}}})).contains("BASE_TYPE_REQUIRED"));
        assert_eq!(refusal(502, &json!("Bad Gateway")), "Discord refused (HTTP 502): Bad Gateway.");
    }
}
