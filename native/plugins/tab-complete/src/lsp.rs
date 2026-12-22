//! A Language Server Protocol client: a language server started with the
//! host's `Desktop::start`, told the code block as a document of its own,
//! and asked what may follow the caret.

use crate::{blocks::Language, words::Kind};
use protoncord_phoenix_api::{Host, LogLevel, NOT_FOUND, Process, Run, Status, TIMEOUT};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    path::Path,
    sync::{
        Arc, Mutex, PoisonError,
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc::{SyncSender, sync_channel},
    },
    time::{Duration, Instant},
};

/// How a language server is started: by the program under `run`, with
/// its arguments. Each runs once, by its key.
#[derive(Clone, Debug, PartialEq)]
pub struct Spec {
    pub key: String,
    pub program: String,
    pub arguments: Vec<String>,
    /// The server the plugin knows, whose settings it gives.
    pub builtin: Option<Server>,
    /// What it is told in `initialize`.
    pub initialization: Value,
}

impl Spec {
    /// The server's name, which is not always its program's: many are run
    /// by `node`.
    pub fn name(&self) -> &str {
        self.key.strip_prefix("added:").unwrap_or(&self.key)
    }
}

/// A language server the plugin knows how to run.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Server {
    LuauLsp,
    Clangd,
    Pyright,
    TypeScript,
    RustAnalyzer,
}

impl Server {
    pub const ALL: [Self; 5] = [Self::LuauLsp, Self::Clangd, Self::Pyright, Self::TypeScript, Self::RustAnalyzer];

    /// The one whose program is `program`.
    pub fn named(program: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|server| server.program() == program)
    }

    /// The languages it is for.
    pub fn languages(self) -> impl Iterator<Item = Language> {
        Language::ALL.into_iter().filter(move |language| Self::of(*language) == Some(self))
    }

    pub fn of(language: Language) -> Option<Self> {
        match language {
            Language::Luau => Some(Self::LuauLsp),
            Language::C | Language::Cpp => Some(Self::Clangd),
            Language::Python => Some(Self::Pyright),
            Language::JavaScript | Language::TypeScript => Some(Self::TypeScript),
            Language::Rust => Some(Self::RustAnalyzer),
            Language::Other => None,
        }
    }

    /// Its name under `run` in the manifest.
    pub fn program(self) -> &'static str {
        match self {
            Self::LuauLsp => "luau-lsp",
            Self::Clangd => "clangd",
            Self::Pyright => "pyright-langserver",
            Self::TypeScript => "typescript-language-server",
            Self::RustAnalyzer => "rust-analyzer",
        }
    }

    /// How it is started, for blocks in `language`.
    pub fn spec(self, folder: &Path, language: Language) -> Spec {
        Spec {
            key: self.program().to_owned(),
            program: self.program().to_owned(),
            arguments: self.arguments(folder),
            builtin: Some(self),
            initialization: self.initialization(language),
        }
    }

    fn arguments(self, folder: &Path) -> Vec<String> {
        match self {
            Self::LuauLsp => {
                let mut arguments = vec!["lsp".to_owned()];
                if folder.join(crate::install::ROBLOX_TYPES).is_file() {
                    arguments.push(format!("--definitions:@roblox={}", crate::install::ROBLOX_TYPES));
                }
                if folder.join(crate::install::ROBLOX_DOCS).is_file() {
                    arguments.push(format!("--docs={}", crate::install::ROBLOX_DOCS));
                }
                arguments
            }
            Self::Clangd => ["--background-index=false", "--header-insertion=never", "--limit-results=100", "--log=error"]
                .map(str::to_owned)
                .to_vec(),
            Self::Pyright | Self::TypeScript => vec!["--stdio".to_owned()],
            Self::RustAnalyzer => Vec::new(),
        }
    }

    /// What it is told in `initialize`.
    fn initialization(self, language: Language) -> Value {
        match self {
            Self::Clangd => {
                let standard = if language == Language::C { "-std=c17" } else { "-std=c++20" };
                json!({ "fallbackFlags": [standard] })
            }
            _ => Value::Null,
        }
    }

    /// Its settings, as `workspace/configuration` asks for them.
    fn settings(self, section: &str) -> Value {
        match (self, section) {
            (Self::LuauLsp, "luau-lsp") => json!({
                "platform": { "type": "roblox" },
                "sourcemap": { "enabled": false },
                "completion": { "enabled": true, "autocompleteEnd": false, "addParentheses": true, "fillCallArguments": true, "imports": { "enabled": false } },
                "diagnostics": { "workspace": false },
            }),
            _ => Value::Null,
        }
    }
}

/// One suggestion a server gave.
#[derive(Clone, Debug, PartialEq)]
pub struct Suggestion {
    pub label: String,
    pub kind: Kind,
    pub detail: String,
    /// What replaces the word typed so far.
    pub insert: String,
    /// What it is matched against what was typed.
    pub filter: String,
    pub sort: String,
    /// What is typed with stops to fill in, when the server gave one,
    /// such as a call with its arguments.
    pub snippet: Option<String>,
}

/// Turns a snippet into its plain text: placeholders keep their default
/// text, tab stops go.
fn plain(snippet: &str) -> String {
    let mut out = String::new();
    let mut chars = snippet.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\\' => {
                if let Some(next) = chars.next() {
                    out.push(next);
                }
            }
            '$' if chars.peek().is_some_and(char::is_ascii_digit) => {
                while chars.peek().is_some_and(char::is_ascii_digit) {
                    chars.next();
                }
            }
            '$' if chars.peek() == Some(&'{') => {
                chars.next();
                while chars.peek().is_some_and(char::is_ascii_digit) {
                    chars.next();
                }
                if chars.peek() == Some(&':') {
                    chars.next();
                }
                // The default text, to the matching brace.
                let mut depth = 1;
                for inner in chars.by_ref() {
                    match inner {
                        '{' => depth += 1,
                        '}' => {
                            depth -= 1;
                            if depth == 0 {
                                break;
                            }
                        }
                        _ => {}
                    }
                    out.push(inner);
                }
            }
            _ => out.push(c),
        }
    }
    out
}

/// The suggestions in a `textDocument/completion` answer.
pub fn suggestions(answer: &Value) -> Vec<Suggestion> {
    let items = answer.get("items").unwrap_or(answer).as_array().cloned().unwrap_or_default();
    items
        .iter()
        .take(300)
        .filter_map(|item| {
            let label = item["label"].as_str()?.trim().trim_start_matches('\u{2022}').trim().to_owned();
            let raw = item["textEdit"]["newText"].as_str().or(item["insertText"].as_str()).unwrap_or(&label);
            let snippet = (item["insertTextFormat"].as_u64() == Some(2) && raw.contains('$')).then(|| raw.to_owned());
            let insert = match &snippet {
                // A call: the name alone, for when its brackets are there.
                Some(snippet) => {
                    let text = plain(snippet);
                    match text.find('(') {
                        Some(bracket) if bracket > 0 && text[..bracket].chars().all(|c| c.is_alphanumeric() || c == '_') => text[..bracket].to_owned(),
                        _ => text,
                    }
                }
                None => raw.to_owned(),
            };
            if insert.is_empty() || raw.contains('\n') {
                return None;
            }
            let detail = item["detail"].as_str().or(item["labelDetails"]["description"].as_str()).unwrap_or("");
            Some(Suggestion {
                kind: Kind::from_lsp(item["kind"].as_u64().unwrap_or(0)),
                detail: detail.lines().next().unwrap_or("").chars().take(60).collect(),
                filter: item["filterText"].as_str().unwrap_or(&label).to_owned(),
                sort: item["sortText"].as_str().unwrap_or(&label).to_owned(),
                insert,
                label,
                snippet,
            })
        })
        .collect()
}

/// A message as the protocol frames it.
pub fn frame(message: &Value) -> Vec<u8> {
    let body = message.to_string();
    let mut out = format!("Content-Length: {}\r\n\r\n", body.len()).into_bytes();
    out.extend_from_slice(body.as_bytes());
    out
}

/// Takes the whole messages off the front of `buffer`.
pub fn unframe(buffer: &mut Vec<u8>) -> Vec<Value> {
    let mut out = Vec::new();
    while let Some(head_end) = buffer.windows(4).position(|window| window == b"\r\n\r\n") {
        let head = String::from_utf8_lossy(&buffer[..head_end]).into_owned();
        let length = head
            .lines()
            .find_map(|line| line.split_once(':').filter(|(name, _)| name.trim().eq_ignore_ascii_case("content-length")))
            .and_then(|(_, value)| value.trim().parse::<usize>().ok());
        let Some(length) = length else {
            // Not a header this understands: drop it.
            buffer.drain(..head_end + 4);
            continue;
        };
        if buffer.len() < head_end + 4 + length {
            break;
        }
        let body: Vec<u8> = buffer.drain(..head_end + 4 + length).skip(head_end + 4).collect();
        if let Ok(value) = serde_json::from_slice(&body) {
            out.push(value);
        }
    }
    out
}

/// A `file:` URI for a path.
pub fn uri(path: &Path) -> String {
    let text = path.to_string_lossy().replace('\\', "/");
    let mut out = String::from("file:///");
    for c in text.trim_start_matches('/').chars() {
        match c {
            'A'..='Z' | 'a'..='z' | '0'..='9' | '/' | '-' | '_' | '.' | '~' => out.push(c),
            ':' => out.push_str("%3A"),
            _ => {
                let mut bytes = [0u8; 4];
                for byte in c.encode_utf8(&mut bytes).bytes() {
                    out.push_str(&format!("%{byte:02X}"));
                }
            }
        }
    }
    out
}

/// What is told when a server is ready, or has ended by itself.
pub type Changed = Box<dyn Fn(&Running) + Send + Sync>;

/// A language server running for the plugin.
pub struct Running {
    pub spec: Spec,
    process: Process,
    next: AtomicU64,
    waiting: Mutex<HashMap<u64, SyncSender<Value>>>,
    ready: AtomicBool,
    alive: AtomicBool,
    /// The documents it was shown, by URI: the version and text last sent.
    documents: Mutex<HashMap<String, (i64, String)>>,
    host: Host,
    started: Instant,
    used: Mutex<Instant>,
    changed: Changed,
}

impl Running {
    /// Starts the server and has it set itself up on a thread of its own.
    /// `NOT_FOUND` when it is not installed. `changed` is called on threads
    /// of its own, when it is ready and when it ends without
    /// [`Running::stop`].
    pub fn start(host: Host, spec: Spec, changed: Changed) -> Result<Arc<Self>, Status> {
        let folder = host.data_dir()?;
        let scratch = folder.join("scratch");
        let _ = std::fs::create_dir_all(&scratch);
        let arguments: Vec<&str> = spec.arguments.iter().map(String::as_str).collect();
        let process = host.desktop()?.start(&Run::new(&spec.program, &arguments))?;
        let initialization = spec.initialization.clone();
        let name = spec.name().to_owned();
        let running = Arc::new(Self {
            spec,
            process,
            next: AtomicU64::new(1),
            waiting: Mutex::new(HashMap::new()),
            ready: AtomicBool::new(false),
            alive: AtomicBool::new(true),
            documents: Mutex::new(HashMap::new()),
            host,
            started: Instant::now(),
            used: Mutex::new(Instant::now()),
            changed,
        });
        let reading = Arc::clone(&running);
        let _ = std::thread::Builder::new().name("tab-complete-lsp-read".into()).spawn(move || reading.read_loop());
        let starting = Arc::clone(&running);
        let root = uri(&scratch);
        let _ = std::thread::Builder::new().name("tab-complete-lsp-start".into()).spawn(move || {
            let params = json!({
                "processId": null,
                "rootUri": root,
                "workspaceFolders": [{ "uri": root, "name": "scratch" }],
                "initializationOptions": initialization,
                "capabilities": {
                    "textDocument": {
                        "synchronization": { "didSave": false },
                        "completion": {
                            "completionItem": { "snippetSupport": true, "documentationFormat": ["plaintext"] },
                            "contextSupport": true,
                        },
                    },
                    "workspace": { "configuration": true, "workspaceFolders": true },
                },
            });
            match starting.request("initialize", params, Duration::from_secs(60)) {
                Some(_) => {
                    starting.notify("initialized", json!({}));
                    starting.ready.store(true, Ordering::Release);
                    starting.host.log(LogLevel::INFO, &format!("{name} is ready"));
                    (starting.changed)(&starting);
                }
                None => {
                    starting.host.log(LogLevel::WARN, &format!("{name} did not start"));
                    starting.ended();
                }
            }
        });
        Ok(running)
    }

    pub fn is_ready(&self) -> bool {
        self.ready.load(Ordering::Acquire) && self.alive.load(Ordering::Acquire)
    }

    pub fn is_alive(&self) -> bool {
        self.alive.load(Ordering::Acquire)
    }

    /// Whether it got as far as being ready, whether or not it still is.
    pub fn was_ready(&self) -> bool {
        self.ready.load(Ordering::Acquire)
    }

    pub fn started(&self) -> Instant {
        self.started
    }

    /// When it was last asked for.
    pub fn used(&self) -> Instant {
        *self.used.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// It is asked for now.
    pub fn touch(&self) {
        *self.used.lock().unwrap_or_else(PoisonError::into_inner) = Instant::now();
    }

    pub fn stop(&self) {
        if self.alive.swap(false, Ordering::AcqRel) {
            let _ = self.process.write(&frame(&json!({ "jsonrpc": "2.0", "method": "exit" })));
            self.process.end();
        }
        self.waiting.lock().unwrap_or_else(PoisonError::into_inner).clear();
    }

    /// It ended by itself, or never answered: told once, unless it was
    /// stopped.
    fn ended(&self) {
        let told = self.alive.swap(false, Ordering::AcqRel);
        self.waiting.lock().unwrap_or_else(PoisonError::into_inner).clear();
        if told {
            self.process.end();
            (self.changed)(self);
        }
    }

    fn read_loop(self: Arc<Self>) {
        let mut buffer = Vec::new();
        while self.alive.load(Ordering::Acquire) {
            match self.process.read(Duration::from_millis(1000)) {
                Ok(bytes) => {
                    buffer.extend_from_slice(&bytes);
                    for message in unframe(&mut buffer) {
                        self.take(message);
                    }
                }
                Err(TIMEOUT) => {}
                Err(status) => {
                    if status != NOT_FOUND {
                        self.host.log(LogLevel::WARN, &format!("{} could not be read: status {status}", self.spec.name()));
                    } else {
                        self.host.log(LogLevel::INFO, &format!("{} ended", self.spec.name()));
                    }
                    self.ended();
                    return;
                }
            }
        }
    }

    fn take(&self, message: Value) {
        let id = message.get("id").cloned();
        match (message.get("method").and_then(Value::as_str), id) {
            // An answer to a request of the plugin's.
            (None, Some(id)) => {
                if let Some(id) = id.as_u64()
                    && let Some(waiter) = self.waiting.lock().unwrap_or_else(PoisonError::into_inner).remove(&id)
                {
                    let _ = waiter.try_send(message.get("result").cloned().unwrap_or(Value::Null));
                }
            }
            // A request of the server's: settings are answered, the rest
            // with nothing.
            (Some(method), Some(id)) => {
                let result = if method == "workspace/configuration" {
                    let items = message["params"]["items"].as_array().cloned().unwrap_or_default();
                    let section = |item: &Value| {
                        self.spec.builtin.map_or(Value::Null, |server| server.settings(item["section"].as_str().unwrap_or("")))
                    };
                    Value::Array(items.iter().map(section).collect())
                } else {
                    Value::Null
                };
                self.send(&json!({ "jsonrpc": "2.0", "id": id, "result": result }));
            }
            _ => {}
        }
    }

    /// To one that has ended it goes nowhere: reading from it tells.
    fn send(&self, message: &Value) {
        let _ = self.process.write(&frame(message));
    }

    fn notify(&self, method: &str, params: Value) {
        self.send(&json!({ "jsonrpc": "2.0", "method": method, "params": params }));
    }

    fn request(&self, method: &str, params: Value, wait: Duration) -> Option<Value> {
        if !self.alive.load(Ordering::Acquire) {
            return None;
        }
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        let (reply, answer) = sync_channel(1);
        self.waiting.lock().unwrap_or_else(PoisonError::into_inner).insert(id, reply);
        self.send(&json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params }));
        let answered = answer.recv_timeout(wait).ok();
        if answered.is_none() {
            self.waiting.lock().unwrap_or_else(PoisonError::into_inner).remove(&id);
            self.notify("$/cancelRequest", json!({ "id": id }));
        }
        answered
    }

    /// What may follow the caret at `(line, character)` of `text`, the code
    /// block as a document named `name`, in the language whose ID and file
    /// extension are `kind`.
    pub fn complete(
        &self,
        name: &str,
        (language_id, extension): (&str, &str),
        text: &str,
        (line, character): (usize, usize),
        trigger: Option<char>,
        wait: Duration,
    ) -> Option<Vec<Suggestion>> {
        if !self.is_ready() {
            return None;
        }
        let folder = self.host.data_dir().ok()?.join("scratch");
        let document = uri(&folder.join(format!("{name}.{extension}")));
        {
            let mut documents = self.documents.lock().unwrap_or_else(PoisonError::into_inner);
            match documents.get_mut(&document) {
                None => {
                    self.notify(
                        "textDocument/didOpen",
                        json!({ "textDocument": { "uri": document, "languageId": language_id, "version": 1, "text": text } }),
                    );
                    documents.insert(document.clone(), (1, text.to_owned()));
                }
                Some((version, sent)) if sent != text => {
                    *version += 1;
                    *sent = text.to_owned();
                    self.notify(
                        "textDocument/didChange",
                        json!({ "textDocument": { "uri": document, "version": *version }, "contentChanges": [{ "text": text }] }),
                    );
                }
                Some(_) => {}
            }
        }
        let context = match trigger {
            Some(c) => json!({ "triggerKind": 2, "triggerCharacter": c.to_string() }),
            None => json!({ "triggerKind": 1 }),
        };
        let params = json!({
            "textDocument": { "uri": document },
            "position": { "line": line, "character": character },
            "context": context,
        });
        self.request("textDocument/completion", params, wait).map(|answer| suggestions(&answer))
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn messages_are_framed_and_unframed() {
        let mut buffer = frame(&json!({ "id": 1, "result": null }));
        buffer.extend(frame(&json!({ "method": "x" })));
        let whole = buffer.len();
        assert!(whole > 0);
        buffer.extend_from_slice(b"Content-Length: 7\r\n\r\n{\"a\"");
        let messages = unframe(&mut buffer);
        assert_eq!(messages.len(), 2);
        assert_eq!(messages[1]["method"], "x");
        assert_eq!(buffer.len(), 25, "the part of a message is kept");
        buffer.extend_from_slice(b":1}");
        assert_eq!(unframe(&mut buffer)[0]["a"], 1);
    }

    #[test]
    fn snippets_become_plain_text() {
        assert_eq!(plain("print(${1:value})$0"), "print(value)");
        assert_eq!(plain("for ${1:i} = 1, ${2:n} do"), "for i = 1, n do");
        assert_eq!(plain("a\\$b"), "a$b");
    }

    #[test]
    fn completion_answers_are_read() {
        let answer = json!({ "isIncomplete": false, "items": [
            { "label": "GetService", "kind": 2, "detail": "(self, name: string) -> Instance", "insertText": "GetService" },
            { "label": " vector", "kind": 7, "textEdit": { "newText": "vector", "range": {} }, "filterText": "vector" },
            { "label": "for", "kind": 15, "insertTextFormat": 2, "insertText": "for ${1:i} = 1, 10 do\n\t$0\nend" },
            { "label": "FindFirstChild", "kind": 2, "insertTextFormat": 2, "insertText": "FindFirstChild(${1:name})$0" },
        ]});
        let found = suggestions(&answer);
        assert_eq!(found.len(), 3, "many-line snippets are left out");
        assert_eq!((found[2].insert.as_str(), found[2].snippet.as_deref()), ("FindFirstChild", Some("FindFirstChild(${1:name})$0")));
        assert_eq!(found[0].snippet, None);
        assert_eq!(found[0].kind, Kind::Method);
        assert_eq!(found[1].label, "vector");
        assert_eq!(found[1].insert, "vector");
        assert_eq!(suggestions(&json!([{ "label": "x" }]))[0].insert, "x");
    }

    #[test]
    fn paths_become_uris() {
        assert_eq!(uri(Path::new(r"C:\Users\A B\x.lua")), "file:///C%3A/Users/A%20B/x.lua");
    }
}
