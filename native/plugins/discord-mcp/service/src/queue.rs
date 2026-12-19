//! The folder the tool server and the plugin talk through.
//!
//! A plugin has no sockets, so the MCP server is a program the AI tool
//! starts (`protonncord-discord-mcp.exe`, installed beside the plugin)
//! and the two pass files in the plugin's own data folder: the server writes
//! `requests/<time>-<id>.json`, the plugin answers in
//! `responses/<id>.json`. Each request carries a secret: the one in
//! `config.json`, which only programs running as the user can read, or one
//! the plugin gave the program when it had it started.

use serde_json::{Value, json};
use std::{
    fs, io,
    path::{Path, PathBuf},
    time::{Duration, SystemTime},
};

/// How old a request may be, in milliseconds. One written while the plugin
/// was not running is never acted on later: the tool that asked has long
/// been told it failed.
pub const STALE: u64 = 30_000;
/// The largest request read.
const MAX_REQUEST: u64 = 4 << 20;
/// How long an answer nobody collected is kept.
const UNCOLLECTED: Duration = Duration::from_secs(120);

/// One thing a tool asked for, with the secret it came with.
#[derive(Debug, PartialEq)]
pub struct Request {
    pub id: String,
    pub secret: String,
    pub tool: String,
    pub arguments: Value,
}

fn write_whole(path: &Path, text: &str) -> io::Result<()> {
    let partial = path.with_extension("tmp");
    fs::write(&partial, text)?;
    // Replacing in one step: the other side never reads half a file.
    fs::rename(&partial, path).or_else(|_| {
        let _ = fs::remove_file(path);
        fs::rename(&partial, path)
    })
}

/// Whether `id` can name a request: it becomes a file's name.
fn is_id(id: &str) -> bool {
    (8..=64).contains(&id.len()) && id.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
}

/// Makes the folders requests and answers are put in.
pub fn make(folder: &Path) -> io::Result<()> {
    for name in ["requests", "responses"] {
        fs::create_dir_all(folder.join(name))?;
    }
    Ok(())
}

/// Makes the folder ready and returns its secret: the one already there,
/// or `fresh` written to `config.json`.
pub fn prepare(folder: &Path, fresh: impl FnOnce() -> String) -> io::Result<String> {
    make(folder)?;
    let config = folder.join("config.json");
    let kept = fs::read_to_string(&config)
        .ok()
        .and_then(|text| serde_json::from_str::<Value>(&text).ok())
        .and_then(|config| config["secret"].as_str().filter(|secret| secret.len() >= 32).map(str::to_owned));
    let secret = match kept {
        Some(secret) => secret,
        None => {
            let secret = fresh();
            write_whole(&config, &json!({ "schemaVersion": 2, "secret": secret }).to_string())?;
            secret
        }
    };
    // Earlier versions kept the tool server here as a script. It would
    // ask for things as they were then; a tool still set up to run it is
    // better told it is gone.
    let _ = fs::remove_file(folder.join("server.mjs"));
    Ok(secret)
}

/// The requests waiting, oldest first.
pub fn waiting(folder: &Path) -> Vec<PathBuf> {
    let Ok(entries) = fs::read_dir(folder.join("requests")) else { return Vec::new() };
    let mut found: Vec<PathBuf> = entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.extension().is_some_and(|extension| extension == "json"))
        .collect();
    // A request's name starts with the time it was written.
    found.sort();
    found
}

/// Takes the request in `path` out of the folder. `None` for one that is
/// not a request, carries no secret long enough to be one, or is older
/// than [`STALE`] at `now` (milliseconds since 1970): it is removed and
/// nothing is done. Whose secret it carries is for the caller to know.
pub fn take(path: &Path, now: u64) -> Option<Request> {
    let small = fs::metadata(path).is_ok_and(|file| file.len() <= MAX_REQUEST);
    let text = small.then(|| fs::read_to_string(path).ok()).flatten();
    let _ = fs::remove_file(path);
    let request: Value = serde_json::from_str(&text?).ok()?;
    let id = request["id"].as_str().filter(|id| is_id(id))?;
    let written = request["createdAt"].as_u64()?;
    let fresh = written <= now.saturating_add(5_000) && now.saturating_sub(written) <= STALE;
    let secret = request["secret"].as_str().filter(|given| given.len() >= 32)?;
    fresh.then(|| Request {
        id: id.to_owned(),
        secret: secret.to_owned(),
        tool: request["tool"].as_str().unwrap_or_default().to_owned(),
        arguments: request.get("arguments").cloned().unwrap_or(Value::Null),
    })
}

/// Writes the answer to request `id`.
pub fn answer(folder: &Path, id: &str, result: &Result<Value, String>) -> io::Result<()> {
    if !is_id(id) {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let answer = match result {
        Ok(result) => json!({ "id": id, "ok": true, "result": result }),
        Err(error) => json!({ "id": id, "ok": false, "error": error }),
    };
    write_whole(&folder.join("responses").join(format!("{id}.json")), &answer.to_string())
}

/// Removes answers nobody collected, and what a server that was stopped
/// left half written.
pub fn sweep(folder: &Path) {
    for name in ["requests", "responses"] {
        for entry in fs::read_dir(folder.join(name)).into_iter().flatten().flatten() {
            let old = entry
                .metadata()
                .and_then(|file| file.modified())
                .is_ok_and(|at| SystemTime::now().duration_since(at).is_ok_and(|age| age > UNCOLLECTED));
            if old {
                let _ = fs::remove_file(entry.path());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn folder(name: &str) -> PathBuf {
        let folder = std::env::temp_dir().join(format!("protonncord-mcp-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&folder);
        folder
    }

    const SECRET: &str = "0123456789abcdef0123456789abcdef";

    fn ask(folder: &Path, name: &str, request: &Value) -> PathBuf {
        let path = folder.join("requests").join(name);
        fs::write(&path, request.to_string()).unwrap();
        path
    }

    #[test]
    fn the_folder_keeps_its_secret_and_loses_the_old_script() {
        let folder = folder("prepare");
        assert_eq!(prepare(&folder, || SECRET.to_owned()).unwrap(), SECRET);
        assert!(folder.join("requests").is_dir() && folder.join("responses").is_dir());
        // A second start keeps the secret tools were given, and removes
        // the script an earlier version wrote.
        fs::write(folder.join("server.mjs"), "old").unwrap();
        assert_eq!(prepare(&folder, || unreachable!()).unwrap(), SECRET);
        assert!(!folder.join("server.mjs").exists());
        // A secret too short to be one is replaced.
        fs::write(folder.join("config.json"), r#"{"secret":"short"}"#).unwrap();
        assert_eq!(prepare(&folder, || "f".repeat(64)).unwrap(), "f".repeat(64));
        let _ = fs::remove_dir_all(&folder);
    }

    #[test]
    fn a_request_is_taken_once_and_answered() {
        let folder = folder("take");
        prepare(&folder, || SECRET.to_owned()).unwrap();
        let request = json!({"id": "abcd-1234", "secret": SECRET, "tool": "api", "arguments": {"path": "/users/@me"}, "createdAt": 1000});
        ask(&folder, "2-b.json", &request);
        ask(&folder, "1-a.json", &request);
        fs::write(folder.join("requests").join("3-c.tmp"), "half").unwrap();
        let found = waiting(&folder);
        assert_eq!(found.iter().map(|path| path.file_name().unwrap().to_str().unwrap()).collect::<Vec<_>>(), ["1-a.json", "2-b.json"]);
        let taken = take(&found[0], 2000).unwrap();
        assert_eq!(
            taken,
            Request { id: "abcd-1234".into(), secret: SECRET.into(), tool: "api".into(), arguments: json!({"path": "/users/@me"}) }
        );
        assert!(!found[0].exists());
        answer(&folder, &taken.id, &Ok(json!({"status": 200}))).unwrap();
        let written: Value = serde_json::from_str(&fs::read_to_string(folder.join("responses").join("abcd-1234.json")).unwrap()).unwrap();
        assert_eq!(written, json!({"id": "abcd-1234", "ok": true, "result": {"status": 200}}));
        answer(&folder, &taken.id, &Err("no".into())).unwrap();
        let refused: Value = serde_json::from_str(&fs::read_to_string(folder.join("responses").join("abcd-1234.json")).unwrap()).unwrap();
        assert_eq!(refused, json!({"id": "abcd-1234", "ok": false, "error": "no"}));
        assert!(answer(&folder, "../escape", &Ok(Value::Null)).is_err());
        let _ = fs::remove_dir_all(&folder);
    }

    #[test]
    fn a_request_that_is_old_or_has_no_secret_is_dropped() {
        let folder = folder("drop");
        prepare(&folder, || SECRET.to_owned()).unwrap();
        let request = |change: &dyn Fn(&mut Value)| {
            let mut request = json!({"id": "abcd-1234", "secret": SECRET, "tool": "api", "arguments": {}, "createdAt": 100_000});
            change(&mut request);
            request
        };
        let cases: [(&str, Value, u64); 7] = [
            ("old", request(&|_| {}), 100_000 + STALE + 1),
            ("ahead", request(&|_| {}), 90_000),
            ("short", request(&|request| request["secret"] = json!("f".repeat(31))), 100_000),
            ("nosecret", request(&|request| request["secret"] = Value::Null), 100_000),
            ("id", request(&|request| request["id"] = json!("../../x")), 100_000),
            ("undated", request(&|request| request["createdAt"] = Value::Null), 100_000),
            ("text", json!("not a request"), 100_000),
        ];
        for (name, request, now) in cases {
            let path = ask(&folder, &format!("{name}.json"), &request);
            assert_eq!(take(&path, now), None, "{name}");
            assert!(!path.exists(), "{name} stays in the folder");
        }
        // Just inside the limits it is taken.
        let path = ask(&folder, "fresh.json", &request(&|_| {}));
        assert!(take(&path, 100_000 + STALE).is_some());
        let _ = fs::remove_dir_all(&folder);
    }
}
