//! What a tool on this PC is doing while it works, read from what it prints
//! as it prints it (the host copies it to a file of the plugin's): the steps
//! a private request's message shows while the user waits.

use crate::backends::Backend;
use serde_json::Value;
use std::{
    collections::HashSet,
    io::{Read, Seek, SeekFrom},
    path::PathBuf,
};

/// The most steps a message shows: the latest.
pub const SHOWN: usize = 6;
/// The longest a step is said.
const LONGEST: usize = 110;

/// A run's output file, read a little more each time.
pub struct Progress {
    backend: Backend,
    path: PathBuf,
    read: u64,
    /// The end of what was read, not yet a whole line.
    partial: Vec<u8>,
    steps: Vec<String>,
    /// The Antigravity CLI's steps already said, by number: it says each
    /// again as it changes.
    seen: HashSet<u64>,
}

impl Progress {
    pub fn new(backend: Backend, path: PathBuf) -> Self {
        Self { backend, path, read: 0, partial: Vec::new(), steps: Vec::new(), seen: HashSet::new() }
    }

    /// Reads what the tool printed since; whether it took a new step.
    pub fn read(&mut self) -> bool {
        let mut more = Vec::new();
        let read = std::fs::File::open(&self.path).and_then(|mut file| {
            file.seek(SeekFrom::Start(self.read))?;
            file.read_to_end(&mut more)
        });
        let Ok(count) = read else { return false };
        self.read += count as u64;
        self.partial.extend_from_slice(&more);
        let Some(end) = self.partial.iter().rposition(|&byte| byte == b'\n') else { return false };
        let whole: Vec<u8> = self.partial.drain(..=end).collect();
        let before = self.steps.len();
        for line in String::from_utf8_lossy(&whole).lines() {
            for step in steps(self.backend, line, &mut self.seen) {
                if self.steps.last() != Some(&step) {
                    self.steps.push(step);
                }
            }
        }
        self.steps.len() != before
    }

    pub fn steps(&self) -> &[String] {
        &self.steps
    }
}

/// The lines a message shows for `steps`: the latest, small, each on its
/// own line, and how many came before them.
pub fn shown(steps: &[String]) -> String {
    let from = steps.len().saturating_sub(SHOWN);
    let mut text = String::new();
    if from > 0 {
        text.push_str(&format!("-# {from} earlier {}\n", if from == 1 { "step" } else { "steps" }));
    }
    for step in &steps[from..] {
        text.push_str(&format!("-# {step}\n"));
    }
    text
}

/// The steps in one line a tool printed.
pub fn steps(backend: Backend, line: &str, seen: &mut HashSet<u64>) -> Vec<String> {
    let Ok(event) = serde_json::from_str::<Value>(line) else { return Vec::new() };
    match backend {
        // Claude Code says each message as a whole: its text and the tools
        // it calls. The Grok CLI says its text the same way, and each tool
        // call as it starts.
        Backend::ClaudeCode | Backend::GrokCli => {
            if event["type"] == "tool_call" && event["subtype"] == "started" {
                let function = &event["tool_call"]["function"];
                let input = match &function["arguments"] {
                    Value::String(text) => serde_json::from_str(text).unwrap_or(Value::Null),
                    other => other.clone(),
                };
                return function["name"].as_str().and_then(|name| tool(name, &input)).into_iter().collect();
            }
            if event["type"] != "assistant" {
                return Vec::new();
            }
            event["message"]["content"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|block| match block["type"].as_str()? {
                    "tool_use" => tool(block["name"].as_str()?, &block["input"]),
                    "text" => said(block["text"].as_str()?),
                    _ => None,
                })
                .collect()
        }
        // Codex says each item as it starts and as it ends: a command or a
        // tool as it starts, the rest once done.
        Backend::Codex => {
            let item = &event["item"];
            let Some(index) = item["id"].as_str().and_then(|id| id.trim_start_matches(|c: char| !c.is_ascii_digit()).parse::<u64>().ok()) else {
                return Vec::new();
            };
            let kind = item["type"].as_str().unwrap_or_default();
            let step = match (event["type"].as_str().unwrap_or_default(), kind) {
                ("item.started", "command_execution") => {
                    item["command"].as_str().map(|command| format!("Ran `{}`", code(unwrapped(command))))
                }
                ("item.started", "mcp_tool_call") => match (item["server"].as_str(), item["tool"].as_str()) {
                    (Some(server), Some(call)) => Some(format!("Used {}: {}", plain(server), plain(call))),
                    _ => Some("Used an MCP tool".to_owned()),
                },
                ("item.completed", "web_search") => tool("web_search", item),
                ("item.completed", "file_change") => {
                    let path = item["changes"][0]["path"].as_str().unwrap_or_default();
                    tool("edit_file", &serde_json::json!({ "path": path }))
                }
                ("item.completed", "agent_message") if item["phase"] != "final_answer" => item["text"].as_str().and_then(said),
                _ => None,
            };
            match step {
                Some(step) if seen.insert(index) => vec![step],
                _ => Vec::new(),
            }
        }
        // The Antigravity CLI says each step as it changes; a tool step once.
        Backend::AntigravityCli => {
            let step = &event["step_update"];
            if event["event"] != "step_update" || step["step_type"] != "tool" {
                return Vec::new();
            }
            let Some(index) = step["step_index"].as_u64() else { return Vec::new() };
            let name = ["tool_name", "name", "title"].iter().find_map(|key| step[key].as_str());
            let input = if step["arguments"].is_null() { &step["input"] } else { &step["arguments"] };
            match name.and_then(|name| tool(name, input)) {
                Some(said) if seen.insert(index) => vec![said],
                None if seen.insert(index) => vec!["Used a tool".to_owned()],
                _ => Vec::new(),
            }
        }
        // OpenCode says each tool call once it is done, and its text a part
        // at a time.
        Backend::OpenCode => {
            let part = &event["part"];
            let step = match event["type"].as_str() {
                Some("tool_use") => part["tool"].as_str().and_then(|name| {
                    // `<server>_<tool>`, for the one server it has.
                    let name = name.strip_prefix("protonncord-agents_").map_or_else(|| name.to_owned(), |call| format!("mcp__protonncord__{call}"));
                    tool(&name, &part["state"]["input"])
                }),
                Some("text") => part["text"].as_str().and_then(said),
                _ => None,
            };
            step.into_iter().collect()
        }
        _ => Vec::new(),
    }
}

/// What the agent said between its steps, as a step: its first line.
fn said(text: &str) -> Option<String> {
    let line = text.lines().map(str::trim).find(|line| !line.is_empty())?;
    // Its answer is tagged, and shows once it is done.
    if line.starts_with('<') {
        return None;
    }
    Some(format!("*{}*", plain(line)))
}

/// A tool call, as a step.
fn tool(name: &str, input: &Value) -> Option<String> {
    let text = |keys: &[&str]| keys.iter().find_map(|key| input[key].as_str()).map(plain);
    let file = |keys: &[&str]| {
        keys.iter().find_map(|key| input[key].as_str()).map(|path| plain(path.rsplit(['/', '\\']).next().unwrap_or(path)))
    };
    let lower = name.to_ascii_lowercase();
    Some(match lower.as_str() {
        "bash" | "powershell" | "shell" | "run_terminal_cmd" | "run_command" | "exec_command" => match text(&["description"]) {
            Some(description) => format!("Ran a command: {description}"),
            None => format!("Ran `{}`", ["command", "cmd"].iter().find_map(|key| input[key].as_str()).map(code).unwrap_or_default()),
        },
        "websearch" | "web_search" | "google_search" | "search_web" => match text(&["query", "q"]) {
            Some(query) => format!("Searched the web for {query}"),
            None => "Searched the web".to_owned(),
        },
        "webfetch" | "web_fetch" | "fetch" | "read_url_content" => match text(&["url"]) {
            Some(url) => format!("Read {url}"),
            None => "Read a page".to_owned(),
        },
        "read" | "read_file" | "view_file" => format!("Read {}", file(&["file_path", "path", "target_file"]).unwrap_or_else(|| "a file".into())),
        "edit" | "multiedit" | "edit_file" | "replace" | "str_replace" => {
            format!("Edited {}", file(&["file_path", "path", "target_file"]).unwrap_or_else(|| "a file".into()))
        }
        "write" | "write_file" | "write_to_file" | "create_file" => {
            format!("Wrote {}", file(&["file_path", "path", "target_file"]).unwrap_or_else(|| "a file".into()))
        }
        "grep" | "glob" | "search_files" | "find_files" | "grep_search" | "list_dir" | "ls" => match text(&["pattern", "query"]) {
            Some(pattern) => format!("Searched files for {pattern}"),
            None => "Looked through files".to_owned(),
        },
        // Its own list of what to do: nothing done yet.
        "todowrite" | "update_plan" => return None,
        "task" | "agent" => match text(&["description"]) {
            Some(description) => format!("Started a helper: {description}"),
            None => "Started a helper".to_owned(),
        },
        _ => match name.strip_prefix("mcp__").and_then(|rest| rest.split_once("__")) {
            Some((server, call)) => format!("Used {}: {}", plain(server), plain(call)),
            None => format!("Used {}", plain(name)),
        },
    })
}

/// One line of `text`, not too long.
fn short(text: &str) -> String {
    let line = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut kept: String = line.chars().take(LONGEST).collect();
    if line.chars().count() > LONGEST {
        kept.push('…');
    }
    kept
}

/// A command without the shell a tool ran it in: Codex runs each in
/// PowerShell, `"powershell.exe" -Command 'echo hi'`.
fn unwrapped(command: &str) -> &str {
    let inner = [" -Command ", " -lc "].iter().find_map(|shell| command.split_once(shell).map(|(_, inner)| inner));
    inner.map_or(command, |inner| inner.trim().trim_matches(['\'', '"']))
}

/// A command, to show in code: nothing in code is markdown, but a backtick
/// would end it.
fn code(text: &str) -> String {
    short(text).replace('`', "'")
}

/// Text made safe to show as a step: one line, not too long, its markdown
/// shown as typed.
fn plain(text: &str) -> String {
    let kept = short(text);
    let mut escaped = String::with_capacity(kept.len());
    for character in kept.chars() {
        if matches!(character, '\\' | '*' | '_' | '~' | '|' | '`' | '<' | '>' | '[' | ']' | '#' | '@') {
            escaped.push('\\');
        }
        escaped.push(character);
    }
    escaped
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn of(backend: Backend, event: Value) -> Vec<String> {
        steps(backend, &event.to_string(), &mut HashSet::new())
    }

    #[test]
    fn claude_codes_steps_are_read() {
        let message = json!({"type": "assistant", "message": {"content": [
            {"type": "thinking", "thinking": ""},
            {"type": "text", "text": "Let me look at the logs.\nThen more."},
            {"type": "tool_use", "name": "Bash", "input": {"command": "git status", "description": "Show what changed"}},
            {"type": "tool_use", "name": "Bash", "input": {"command": "ls `x`"}},
            {"type": "tool_use", "name": "WebSearch", "input": {"query": "rust *nightly*"}},
            {"type": "tool_use", "name": "Read", "input": {"file_path": "C:\\a\\b\\lib.rs"}},
            {"type": "tool_use", "name": "mcp__protonncord_discord__discord_send_dm", "input": {}},
            {"type": "tool_use", "name": "TodoWrite", "input": {}},
            {"type": "text", "text": "<message>banana</message>"},
        ]}});
        assert_eq!(
            of(Backend::ClaudeCode, message),
            [
                "*Let me look at the logs.*",
                "Ran a command: Show what changed",
                "Ran `ls 'x'`",
                "Searched the web for rust \\*nightly\\*",
                "Read lib.rs",
                "Used protonncord\\_discord: discord\\_send\\_dm",
            ]
        );
        assert!(of(Backend::ClaudeCode, json!({"type": "result", "result": "x"})).is_empty());
        assert!(steps(Backend::ClaudeCode, "not json", &mut HashSet::new()).is_empty());
    }

    #[test]
    fn the_other_tools_steps_are_read() {
        let started = json!({"type": "tool_call", "subtype": "started", "tool_call": {"function": {"name": "web_search", "arguments": "{\"query\":\"who\"}"}}});
        assert_eq!(of(Backend::GrokCli, started), ["Searched the web for who"]);
        let done = json!({"type": "tool_call", "subtype": "completed", "tool_call": {"function": {"name": "web_search"}}});
        assert!(of(Backend::GrokCli, done).is_empty());
        let mut seen = HashSet::new();
        let step = json!({"event": "step_update", "step_update": {"step_index": 3, "step_type": "tool", "state": "RUNNING"}}).to_string();
        assert_eq!(steps(Backend::AntigravityCli, &step, &mut seen), ["Used a tool"]);
        assert!(steps(Backend::AntigravityCli, &step, &mut seen).is_empty(), "a step is said once");
        let call = |tool: &str, input: Value| json!({"type": "tool_use", "part": {"type": "tool", "tool": tool, "state": {"status": "completed", "input": input}}});
        assert_eq!(of(Backend::OpenCode, call("websearch", json!({"query": "who"}))), ["Searched the web for who"]);
        assert_eq!(of(Backend::OpenCode, call("protonncord-agents_discord_read_messages", json!({}))), ["Used protonncord: discord\\_read\\_messages"]);
        assert!(of(Backend::OpenCode, json!({"type": "text", "part": {"text": "<message>banana</message>"}})).is_empty());
        assert!(of(Backend::Codex, json!({"type": "assistant"})).is_empty());
        let mut seen = HashSet::new();
        let command = json!({"type": "item.started", "item": {"id": "item_1", "type": "command_execution",
            "command": "\"C:\\WINDOWS\\System32\\WindowsPowerShell\\v1.0\\powershell.exe\" -Command 'echo hi'", "status": "in_progress"}});
        assert_eq!(steps(Backend::Codex, &command.to_string(), &mut seen), ["Ran `echo hi`"]);
        let ended = json!({"type": "item.completed", "item": {"id": "item_1", "type": "command_execution", "command": "echo hi"}});
        assert!(steps(Backend::Codex, &ended.to_string(), &mut seen).is_empty());
        let said = json!({"type": "item.completed", "item": {"id": "item_0", "type": "agent_message", "text": "I'll run it.", "phase": "commentary"}});
        assert_eq!(steps(Backend::Codex, &said.to_string(), &mut seen), ["*I'll run it.*"]);
        let answer = json!({"type": "item.completed", "item": {"id": "item_2", "type": "agent_message", "text": "ok", "phase": "final_answer"}});
        assert!(steps(Backend::Codex, &answer.to_string(), &mut seen).is_empty(), "the answer shows once it is done");
        let search = json!({"type": "item.completed", "item": {"id": "item_3", "type": "web_search", "query": "who"}});
        assert_eq!(steps(Backend::Codex, &search.to_string(), &mut seen), ["Searched the web for who"]);
    }

    #[test]
    fn a_file_is_read_as_it_grows_and_shown_latest_first() {
        let path = std::env::temp_dir().join(format!("agents-progress-{}.jsonl", std::process::id()));
        let line = |command: &str| {
            format!("{}\n", json!({"type": "assistant", "message": {"content": [{"type": "tool_use", "name": "Bash", "input": {"command": command}}]}}))
        };
        std::fs::write(&path, "").unwrap();
        let mut progress = Progress::new(Backend::ClaudeCode, path.clone());
        assert!(!progress.read());
        let first = line("one");
        std::fs::write(&path, &first[..10]).unwrap();
        assert!(!progress.read(), "half a line waits for the rest");
        let mut whole = first.clone();
        for at in 2..=8 {
            whole.push_str(&line(&at.to_string()));
        }
        std::fs::write(&path, &whole).unwrap();
        assert!(progress.read());
        assert_eq!(progress.steps().len(), 8);
        let text = shown(progress.steps());
        assert!(text.starts_with("-# 2 earlier steps\n-# Ran `3`\n"), "{text}");
        assert!(text.ends_with("-# Ran `8`\n"));
        let _ = std::fs::remove_file(&path);
    }
}
