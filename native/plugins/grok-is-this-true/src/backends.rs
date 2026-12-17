//! What answers: an AI service's API with the user's key, or an AI tool
//! installed on this PC, signed in with the user's own subscription.
//!
//! Each backend is a pure pair: the request made from a [`Prompt`], and the
//! answer read from what came back, so both are tested without a network.

use base64::Engine as _;
use serde_json::{Value, json};

/// How hard a model thinks, as the page names it and as the backends take
/// it: quick answers come soonest.
pub const EFFORTS: &[(&str, &str)] = &[("Quick", "low"), ("Balanced", "medium"), ("Deep", "high")];

/// The effort `word` names, as the backends take it; low for anything else.
pub fn effort(word: &str) -> &'static str {
    EFFORTS.iter().map(|(_, effort)| *effort).find(|effort| *effort == word).unwrap_or("low")
}

/// The ways of answering, in the order the page lists them.
pub const NAMES: &[&str] = &[
    "Claude Code",
    "Codex",
    "Grok CLI",
    "Anthropic API",
    "OpenAI API",
    "xAI API",
    "OpenRouter API",
    "Gemini API",
];

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Backend {
    ClaudeCode,
    Codex,
    GrokCli,
    Anthropic,
    OpenAi,
    Xai,
    OpenRouter,
    Gemini,
}

impl Backend {
    pub fn named(name: &str) -> Self {
        match NAMES.iter().position(|known| *known == name) {
            Some(1) => Self::Codex,
            Some(2) => Self::GrokCli,
            Some(3) => Self::Anthropic,
            Some(4) => Self::OpenAi,
            Some(5) => Self::Xai,
            Some(6) => Self::OpenRouter,
            Some(7) => Self::Gemini,
            _ => Self::ClaudeCode,
        }
    }

    pub fn name(self) -> &'static str {
        NAMES[self as usize]
    }

    /// The program it runs, for a tool on this PC.
    pub fn program(self) -> Option<&'static str> {
        match self {
            Self::ClaudeCode => Some("claude"),
            Self::Codex => Some("codex"),
            Self::GrokCli => Some("grok"),
            _ => None,
        }
    }

    /// The environment variable its key may come from, for an API.
    pub fn key_variable(self) -> Option<&'static str> {
        match self {
            Self::Anthropic => Some("ANTHROPIC_API_KEY"),
            Self::OpenAi => Some("OPENAI_API_KEY"),
            Self::Xai => Some("XAI_API_KEY"),
            Self::OpenRouter => Some("OPENROUTER_API_KEY"),
            Self::Gemini => Some("GEMINI_API_KEY"),
            _ => None,
        }
    }

    /// The model used when the page names none. A tool on this PC uses the
    /// one it is set to.
    pub fn default_model(self) -> &'static str {
        match self {
            Self::Anthropic => "claude-opus-5-5",
            Self::OpenAi => "gpt-5-mini",
            Self::Xai => "grok-4",
            Self::OpenRouter => "openrouter/auto",
            Self::Gemini => "gemini-2.5-flash",
            _ => "",
        }
    }

    /// Whether how hard it thinks can be chosen. Grok's models think as
    /// they do: the Grok CLI ignores an effort and xAI's take none.
    pub fn thinks(self) -> bool {
        !matches!(self, Self::GrokCli | Self::Xai)
    }

    /// Whether it is shown the pictures in the message replied to.
    pub fn sees_images(self) -> bool {
        !matches!(self, Self::GrokCli)
    }
}

/// A picture in the message replied to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Image {
    pub media_type: String,
    pub bytes: Vec<u8>,
}

impl Image {
    fn base64(&self) -> String {
        base64::engine::general_purpose::STANDARD.encode(&self.bytes)
    }

    fn data_url(&self) -> String {
        format!("data:{};base64,{}", self.media_type, self.base64())
    }

    /// The file name it is written to for a tool that reads files.
    pub fn file_name(&self, index: usize) -> String {
        let extension = match self.media_type.as_str() {
            "image/jpeg" => "jpg",
            "image/gif" => "gif",
            "image/webp" => "webp",
            _ => "png",
        };
        format!("image-{index}.{extension}")
    }
}

/// What every backend is asked.
#[derive(Clone, Debug)]
pub struct Prompt {
    /// How to answer: the same for every question.
    pub system: String,
    /// The conversation and the question.
    pub text: String,
    pub images: Vec<Image>,
    pub web: bool,
    /// Empty for the backend's own.
    pub model: String,
    /// Whether a tool on this PC may run commands and the MCP servers
    /// chosen first.
    pub act: bool,
    /// How hard it thinks: low, medium or high.
    pub effort: &'static str,
    /// For one that acts, the arguments that keep it to the MCP servers
    /// the user chose.
    pub servers: Vec<String>,
}

impl Prompt {
    fn model(&self, backend: Backend) -> String {
        if self.model.is_empty() { backend.default_model().to_owned() } else { self.model.clone() }
    }

    /// The system text and the question as one, for a tool that takes one
    /// text.
    pub fn whole(&self) -> String {
        format!("{}\n\n{}", self.system, self.text)
    }
}

/// An HTTPS request to an API.
#[derive(Debug)]
pub struct HttpRequest {
    pub url: String,
    pub headers: Vec<(&'static str, String)>,
    pub body: String,
}

/// The request an API backend makes, with the key.
pub fn http_request(backend: Backend, prompt: &Prompt, key: &str) -> Option<HttpRequest> {
    let model = prompt.model(backend);
    let json_type = ("Content-Type", "application/json".to_owned());
    Some(match backend {
        Backend::Anthropic => {
            let mut content: Vec<Value> = prompt
                .images
                .iter()
                .map(|image| {
                    json!({"type": "image", "source": {"type": "base64", "media_type": image.media_type, "data": image.base64()}})
                })
                .collect();
            content.push(json!({"type": "text", "text": prompt.text}));
            HttpRequest {
                url: "https://api.anthropic.com/v1/messages".into(),
                headers: vec![("x-api-key", key.to_owned()), ("anthropic-version", "2026-10-21".into()), json_type],
                body: anthropic_body(&model, &prompt.system, &[json!({"role": "user", "content": content})], prompt.web, prompt.effort)
                    .to_string(),
            }
        }
        Backend::OpenAi | Backend::Xai => {
            let mut content = vec![json!({"type": "input_text", "text": prompt.text})];
            content.extend(prompt.images.iter().map(|image| json!({"type": "input_image", "image_url": image.data_url()})));
            let mut body = json!({
                "model": model,
                "instructions": prompt.system,
                "input": [{"role": "user", "content": content}],
                "max_output_tokens": 4096,
            });
            if prompt.web {
                body["tools"] = json!([{"type": "web_search"}]);
            }
            // Only OpenAI's reasoning models take an effort; xAI's take none.
            let reasons = model.starts_with("gpt-5") || model.starts_with('o') && model[1..].starts_with(|c: char| c.is_ascii_digit());
            if backend == Backend::OpenAi && reasons {
                body["reasoning"] = json!({"effort": prompt.effort});
            }
            let host = if backend == Backend::OpenAi { "api.openai.com" } else { "api.x.ai" };
            HttpRequest {
                url: format!("https://{host}/v1/responses"),
                headers: vec![("Authorization", format!("Bearer {key}")), json_type],
                body: body.to_string(),
            }
        }
        Backend::OpenRouter => {
            let mut content = vec![json!({"type": "text", "text": prompt.text})];
            content.extend(prompt.images.iter().map(|image| json!({"type": "image_url", "image_url": {"url": image.data_url()}})));
            let mut body = json!({
                "model": model,
                "messages": [{"role": "system", "content": prompt.system}, {"role": "user", "content": content}],
                "max_tokens": 4096,
            });
            if prompt.web {
                body["plugins"] = json!([{"id": "web"}]);
            }
            // OpenRouter passes it to a model that reasons, and drops it
            // for one that does not.
            body["reasoning"] = json!({"effort": prompt.effort});
            HttpRequest {
                url: "https://openrouter.ai/api/v1/chat/completions".into(),
                headers: vec![("Authorization", format!("Bearer {key}")), json_type],
                body: body.to_string(),
            }
        }
        Backend::Gemini => {
            let mut parts = vec![json!({"text": prompt.text})];
            parts.extend(
                prompt.images.iter().map(|image| json!({"inlineData": {"mimeType": image.media_type, "data": image.base64()}})),
            );
            let mut body = json!({
                "systemInstruction": {"parts": [{"text": prompt.system}]},
                "contents": [{"role": "user", "parts": parts}],
                "generationConfig": {"maxOutputTokens": 4096},
            });
            if prompt.web {
                body["tools"] = json!([{"google_search": {}}]);
            }
            // Gemini 2.5 thinks within a budget of tokens; later models by a
            // level, low or high.
            if model.starts_with("gemini-2.5") {
                let budget = match prompt.effort {
                    "high" => 16384,
                    "medium" => 4096,
                    _ => 512,
                };
                body["generationConfig"]["thinkingConfig"] = json!({"thinkingBudget": budget});
            } else if model.starts_with("gemini-") && !model.starts_with("gemini-1") && !model.starts_with("gemini-2") {
                let level = if prompt.effort == "low" { "low" } else { "high" };
                body["generationConfig"]["thinkingConfig"] = json!({"thinkingLevel": level});
            }
            // The model is part of the path: only what a model's name can be.
            if model.is_empty() || !model.bytes().all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_')) {
                return None;
            }
            HttpRequest {
                url: format!("https://generativelanguage.googleapis.com/v1beta/models/{model}:generateContent"),
                headers: vec![("x-goog-api-key", key.to_owned()), json_type],
                body: body.to_string(),
            }
        }
        _ => return None,
    })
}

/// The body of a Messages API request.
pub fn anthropic_body(model: &str, system: &str, messages: &[Value], web: bool, effort: &str) -> Value {
    let mut body = json!({"model": model, "max_tokens": 4096, "system": system, "messages": messages});
    // The fifth generation takes an effort; older models do not all take it.
    if ["claude-opus-5", "claude-sonnet-5", "claude-haiku-5", "claude-fable-5", "claude-mythos-5"]
        .iter()
        .any(|family| model.starts_with(family))
    {
        body["output_config"] = json!({"effort": effort});
    }
    if web {
        let older = model.starts_with("claude-3") || model.contains("-4-5") || model.contains("-4-1") || model.starts_with("claude-opus-4-0") || model.starts_with("claude-sonnet-4-0");
        let kind = if older { "web_search_20250305" } else { "web_search_20260209" };
        body["tools"] = json!([{"type": kind, "name": "web_search", "max_uses": 3}]);
    }
    body
}

/// What an API answered, or why it did not.
#[derive(Debug, PartialEq, Eq)]
pub enum Answer {
    Text(String),
    /// The Messages API paused a long turn: send it again with this
    /// assistant content after the question.
    Paused(Value),
    Failed(String),
}

/// The error message an API sent, if its answer has one.
fn api_error(value: &Value) -> Option<String> {
    let error = value.get("error")?;
    let message = error.get("message").and_then(Value::as_str).or_else(|| error.as_str()).unwrap_or("an error");
    Some(message.to_owned())
}

/// Reads an API's answer to [`http_request`].
pub fn read_answer(backend: Backend, status: u32, body: &[u8]) -> Answer {
    let Ok(value) = serde_json::from_slice::<Value>(body) else {
        return Answer::Failed(format!("{} answered {status} with something that is not JSON", backend.name()));
    };
    if let Some(message) = api_error(&value) {
        return Answer::Failed(format!("{} said ({status}): {message}", backend.name()));
    }
    if !(200..300).contains(&status) {
        return Answer::Failed(format!("{} answered {status}", backend.name()));
    }
    let text = match backend {
        Backend::Anthropic => {
            match value.get("stop_reason").and_then(Value::as_str) {
                Some("pause_turn") => return Answer::Paused(value["content"].clone()),
                Some("refusal") => return Answer::Failed("Claude declined to answer".into()),
                _ => {}
            }
            let blocks = value["content"].as_array().cloned().unwrap_or_default();
            // What it wrote after its last search: before that it may say
            // what it is about to look up.
            let after = blocks.iter().rposition(|block| block["type"].as_str().is_some_and(|kind| kind.ends_with("_tool_result")));
            blocks[after.map_or(0, |at| at + 1)..]
                .iter()
                .filter(|block| block["type"] == "text")
                .filter_map(|block| block["text"].as_str())
                .collect::<String>()
        }
        Backend::OpenAi | Backend::Xai => {
            let output = value["output"].as_array().cloned().unwrap_or_default();
            let message = output.iter().rev().find(|item| item["type"] == "message");
            message
                .and_then(|message| message["content"].as_array())
                .map(|parts| {
                    parts.iter().filter(|part| part["type"] == "output_text").filter_map(|part| part["text"].as_str()).collect()
                })
                .or_else(|| value["output_text"].as_str().map(str::to_owned))
                .unwrap_or_default()
        }
        Backend::OpenRouter => value["choices"][0]["message"]["content"].as_str().unwrap_or_default().to_owned(),
        Backend::Gemini => value["candidates"][0]["content"]["parts"]
            .as_array()
            .map(|parts| parts.iter().filter(|part| part["thought"] != true).filter_map(|part| part["text"].as_str()).collect())
            .unwrap_or_default(),
        _ => String::new(),
    };
    if text.trim().is_empty() { Answer::Failed(format!("{} gave no answer", backend.name())) } else { Answer::Text(text) }
}

/// A run of a tool on this PC: its arguments, what it is given to read,
/// and the pictures written beside it first.
#[derive(Debug)]
pub struct ToolRun {
    pub arguments: Vec<String>,
    pub input: Vec<u8>,
    pub files: Vec<(String, Vec<u8>)>,
}

/// The file Claude Code reads its instructions from, in the plugin's data
/// folder, where the tools run.
pub const SYSTEM_FILE: &str = "answer-instructions.txt";

/// How a tool on this PC is run. Unless it may act, none of them gets a
/// tool that reaches the PC: no shell, no files, no MCP servers, nothing of
/// the user's own settings that could add them; at most a web search. One
/// that may act has a shell, and the MCP servers the user chose, each step
/// approved by its own automatic review, which is told what the user asked.
/// What it is asked goes in on its input, never on its command line.
pub fn tool_run(backend: Backend, prompt: &Prompt) -> Option<ToolRun> {
    let owned = |list: &[&str]| list.iter().map(|&argument| argument.to_owned()).collect::<Vec<_>>();
    let mut run = match backend {
        Backend::ClaudeCode if prompt.act => {
            let mut arguments = owned(&[
                "-p",
                "--no-session-persistence",
                "--permission-mode",
                "auto",
                "--permission-prompts",
                "none",
                "--input-format",
                "stream-json",
                "--output-format",
                "stream-json",
                "--verbose",
                "--append-system-prompt-file",
                SYSTEM_FILE,
                "--effort",
                prompt.effort,
                // A shell and a reader are enough to act; each tool more is
                // more to read before every answer.
                "--tools",
                if prompt.web { "Bash,PowerShell,Read,WebSearch,WebFetch" } else { "Bash,PowerShell,Read" },
            ]);
            // A search is asked for, not a permission prompt answered:
            // nobody is there to answer one.
            if prompt.web {
                arguments.extend(["--allowedTools".to_owned(), "WebSearch,WebFetch".to_owned()]);
            }
            arguments.extend(prompt.servers.iter().cloned());
            if !prompt.model.is_empty() {
                arguments.extend(["--model".to_owned(), prompt.model.clone()]);
            }
            ToolRun {
                arguments,
                input: claude_input(prompt),
                files: vec![(SYSTEM_FILE.to_owned(), prompt.system.clone().into_bytes())],
            }
        }
        Backend::ClaudeCode => {
            let mut arguments = owned(&[
                "-p",
                "--restricted",
                "--strict-mcp-config",
                "--no-session-persistence",
                "--permission-prompts",
                "none",
                "--tools",
                if prompt.web { "WebSearch" } else { "" },
                "--effort",
                prompt.effort,
                "--input-format",
                "stream-json",
                "--output-format",
                "stream-json",
                "--verbose",
                "--system-prompt-file",
                SYSTEM_FILE,
            ]);
            // The search the tool list names must also be allowed: with
            // nobody to answer a permission prompt, it is refused otherwise.
            if prompt.web {
                arguments.extend(["--allowedTools".to_owned(), "WebSearch".to_owned()]);
            }
            if !prompt.model.is_empty() {
                arguments.extend(["--model".to_owned(), prompt.model.clone()]);
            }
            ToolRun {
                arguments,
                input: claude_input(prompt),
                files: vec![(SYSTEM_FILE.to_owned(), prompt.system.clone().into_bytes())],
            }
        }
        Backend::Codex => {
            let mut arguments = if prompt.act {
                // Its own settings, each step reviewed; of its MCP servers, the
                // ones chosen only.
                let mut arguments = owned(&["exec", "--skip-git-repo-check", "--ephemeral", "--approve-for-me", "--color", "never"]);
                arguments.extend(prompt.servers.iter().cloned());
                arguments
            } else {
                let mut arguments = owned(&[
                    "exec",
                    "--skip-git-repo-check",
                    "--ephemeral",
                    "--ignore-user-config",
                    "--ignore-rules",
                    "--sandbox",
                    "read-only",
                    "--color",
                    "never",
                ]);
                for feature in ["shell_tool", "unified_exec", "apps", "plugins", "browser_use", "in_app_browser", "image_generation"] {
                    arguments.extend(["--disable".to_owned(), feature.to_owned()]);
                }
                arguments
            };
            arguments.extend(["-c".to_owned(), format!("web_search='{}'", if prompt.web { "live" } else { "disabled" })]);
            arguments.extend(["-c".to_owned(), format!("model_reasoning_effort='{}'", prompt.effort)]);
            if !prompt.model.is_empty() {
                arguments.extend(["-m".to_owned(), prompt.model.clone()]);
            }
            let mut files = Vec::new();
            for (index, image) in prompt.images.iter().enumerate() {
                let name = image.file_name(index + 1);
                arguments.extend(["-i".to_owned(), name.clone()]);
                files.push((name, image.bytes.clone()));
            }
            arguments.push("-".to_owned());
            ToolRun { arguments, input: prompt.whole().into_bytes(), files }
        }
        Backend::GrokCli => {
            let mut arguments = if prompt.act {
                owned(&["-p", "--no-memory", "--permission-mode", "auto", "--output-format", "plain"])
            } else {
                owned(&[
                    "-p",
                    "--tools",
                    "",
                    "--no-subagents",
                    "--no-memory",
                    "--permission-mode",
                    "dontAsk",
                    "--output-format",
                    "plain",
                ])
            };
            if !prompt.web {
                arguments.push("--disable-web-search".to_owned());
            }
            if !prompt.model.is_empty() {
                arguments.extend(["-m".to_owned(), prompt.model.clone()]);
            }
            ToolRun { arguments, input: prompt.whole().into_bytes(), files: Vec::new() }
        }
        _ => return None,
    };
    // A model's name is one plain word; anything else would be more than a
    // name on the command line.
    if !prompt.model.bytes().all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'/' | b':' | b'[' | b']')) {
        return None;
    }
    run.arguments.shrink_to_fit();
    Some(run)
}

/// Claude Code's input: one user message, the pictures first.
fn claude_input(prompt: &Prompt) -> Vec<u8> {
    let mut content: Vec<Value> = prompt
        .images
        .iter()
        .map(|image| json!({"type": "image", "source": {"type": "base64", "media_type": image.media_type, "data": image.base64()}}))
        .collect();
    content.push(json!({"type": "text", "text": prompt.text}));
    let line = json!({"type": "user", "message": {"role": "user", "content": content}});
    format!("{line}\n").into_bytes()
}

/// What follows the last blank line of `text`.
fn last_paragraph(text: &str) -> &str {
    let text = text.trim();
    let normalised = text.rfind("\n\n").or_else(|| text.rfind("\r\n\r\n"));
    normalised.map_or(text, |at| text[at..].trim())
}

/// Reads what a tool on this PC printed.
pub fn read_tool(backend: Backend, code: i32, output: &[u8], errors: &[u8]) -> Result<String, String> {
    let output = String::from_utf8_lossy(output);
    let errors = String::from_utf8_lossy(errors);
    // The last line of what it complained about says the most.
    let complaint = || {
        errors
            .lines()
            .rev()
            .map(str::trim)
            .find(|line| !line.is_empty())
            .map(|line| line.chars().take(200).collect::<String>())
            .unwrap_or_else(|| format!("it ended with code {code}"))
    };
    let text = match backend {
        Backend::ClaudeCode => {
            let result = output
                .lines()
                .filter_map(|line| serde_json::from_str::<Value>(line).ok())
                .rfind(|event| event["type"] == "result");
            match result {
                Some(result) if result["is_error"] == true || result["subtype"] != "success" => {
                    let why = result["result"].as_str().or_else(|| result["subtype"].as_str()).unwrap_or("an error");
                    return Err(format!("Claude Code: {}", why.chars().take(200).collect::<String>()));
                }
                Some(result) => result["result"].as_str().unwrap_or_default().to_owned(),
                None => return Err(format!("Claude Code: {}", complaint())),
            }
        }
        // The Grok CLI may say what it is about to do before it answers:
        // the answer is what it printed last.
        Backend::GrokCli => last_paragraph(&output).to_owned(),
        _ => output.trim().to_owned(),
    };
    if text.trim().is_empty() {
        return Err(format!("{}: {}", backend.name(), complaint()));
    }
    if code != 0 && backend != Backend::ClaudeCode {
        return Err(format!("{}: {}", backend.name(), complaint()));
    }
    Ok(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn prompt(web: bool) -> Prompt {
        Prompt {
            system: "Be short.".into(),
            text: "who is this".into(),
            images: vec![Image { media_type: "image/png".into(), bytes: vec![1, 2, 3] }],
            web,
            model: String::new(),
            act: false,
            effort: "low",
            servers: Vec::new(),
        }
    }

    #[test]
    fn every_backend_has_a_name_that_comes_back() {
        for name in NAMES {
            assert_eq!(Backend::named(name).name(), *name);
        }
        assert_eq!(Backend::named("something else"), Backend::ClaudeCode);
    }

    #[test]
    fn the_messages_api_is_asked_with_the_picture_first_and_a_search() {
        let request = http_request(Backend::Anthropic, &prompt(true), "key").unwrap();
        let body: Value = serde_json::from_str(&request.body).unwrap();
        assert_eq!(request.url, "https://api.anthropic.com/v1/messages");
        assert!(request.headers.contains(&("anthropic-version", "2026-10-21".into())));
        assert_eq!(body["model"], "claude-opus-5-5");
        assert_eq!(body["output_config"]["effort"], "low");
        assert_eq!(body["tools"][0]["type"], "web_search_20260209");
        let content = &body["messages"][0]["content"];
        assert_eq!(content[0]["source"]["data"], "AQID");
        assert_eq!(content[1]["text"], "who is this");
        let deep: Value = serde_json::from_str(&http_request(Backend::Anthropic, &Prompt { effort: "high", ..prompt(false) }, "k").unwrap().body).unwrap();
        assert_eq!(deep["output_config"]["effort"], "high");
        let older: Value = anthropic_body("claude-haiku-4-5", "s", &[], true, "low");
        assert_eq!(older["tools"][0]["type"], "web_search_20250305");
        assert!(older.get("output_config").is_none());
        assert!(anthropic_body("claude-opus-5-5", "s", &[], false, "low").get("tools").is_none());
    }

    #[test]
    fn the_other_apis_are_asked_their_own_way() {
        let openai: Value = serde_json::from_str(&http_request(Backend::OpenAi, &prompt(true), "k").unwrap().body).unwrap();
        assert_eq!(openai["input"][0]["content"][1]["image_url"], "data:image/png;base64,AQID");
        assert_eq!(openai["tools"][0]["type"], "web_search");
        let xai = http_request(Backend::Xai, &prompt(false), "k").unwrap();
        assert_eq!(xai.url, "https://api.x.ai/v1/responses");
        assert!(serde_json::from_str::<Value>(&xai.body).unwrap().get("tools").is_none());
        let router: Value = serde_json::from_str(&http_request(Backend::OpenRouter, &prompt(true), "k").unwrap().body).unwrap();
        assert_eq!(router["messages"][0]["role"], "system");
        assert_eq!(router["plugins"][0]["id"], "web");
        let gemini = http_request(Backend::Gemini, &prompt(true), "k").unwrap();
        assert!(gemini.url.ends_with("/models/gemini-2.5-flash:generateContent"));
        let odd = Prompt { model: "../x?y".into(), ..prompt(false) };
        assert!(http_request(Backend::Gemini, &odd, "k").is_none());
        assert!(http_request(Backend::ClaudeCode, &prompt(false), "k").is_none());
    }

    #[test]
    fn answers_are_read_from_what_each_api_sends() {
        let anthropic = br#"{"stop_reason":"end_turn","content":[
            {"type":"text","text":"Let me look."},
            {"type":"server_tool_use","name":"web_search"},
            {"type":"web_search_tool_result","content":[]},
            {"type":"text","text":"that's "},{"type":"text","text":"Linus"}]}"#;
        assert_eq!(read_answer(Backend::Anthropic, 200, anthropic), Answer::Text("that's Linus".into()));
        let paused = br#"{"stop_reason":"pause_turn","content":[{"type":"text","text":"x"}]}"#;
        assert!(matches!(read_answer(Backend::Anthropic, 200, paused), Answer::Paused(_)));
        let refused = br#"{"stop_reason":"refusal","content":[]}"#;
        assert!(matches!(read_answer(Backend::Anthropic, 200, refused), Answer::Failed(_)));
        let error = br#"{"type":"error","error":{"type":"authentication_error","message":"invalid x-api-key"}}"#;
        assert_eq!(read_answer(Backend::Anthropic, 401, error), Answer::Failed("Anthropic API said (401): invalid x-api-key".into()));
        let openai = br#"{"output":[{"type":"web_search_call"},{"type":"message","content":[{"type":"output_text","text":"yes"}]}]}"#;
        assert_eq!(read_answer(Backend::OpenAi, 200, openai), Answer::Text("yes".into()));
        let router = br#"{"choices":[{"message":{"content":"nope"}}]}"#;
        assert_eq!(read_answer(Backend::OpenRouter, 200, router), Answer::Text("nope".into()));
        let gemini = br#"{"candidates":[{"content":{"parts":[{"text":"hm","thought":true},{"text":"true"}]}}]}"#;
        assert_eq!(read_answer(Backend::Gemini, 200, gemini), Answer::Text("true".into()));
        assert!(matches!(read_answer(Backend::OpenRouter, 200, b"{}"), Answer::Failed(_)));
        assert!(matches!(read_answer(Backend::OpenRouter, 502, b"<html>"), Answer::Failed(_)));
    }

    #[test]
    fn tools_on_this_pc_get_no_way_to_the_pc_and_the_question_on_their_input() {
        let claude = tool_run(Backend::ClaudeCode, &prompt(true)).unwrap();
        let joined = claude.arguments.join(" ");
        for needed in ["--restricted", "--strict-mcp-config", "--tools WebSearch", "--permission-prompts none"] {
            assert!(joined.contains(needed), "{needed}");
        }
        assert!(!joined.contains("who is this"), "the question is not on the command line");
        let line: Value = serde_json::from_slice(claude.input.strip_suffix(b"\n").unwrap()).unwrap();
        assert_eq!(line["message"]["content"][0]["type"], "image");
        assert_eq!(claude.files, [(SYSTEM_FILE.to_owned(), b"Be short.".to_vec())]);
        let without = tool_run(Backend::ClaudeCode, &prompt(false)).unwrap();
        let at = without.arguments.iter().position(|argument| argument == "--tools").unwrap();
        assert_eq!(without.arguments[at + 1], "");

        let codex = tool_run(Backend::Codex, &prompt(false)).unwrap();
        let joined = codex.arguments.join(" ");
        assert!(joined.contains("--disable shell_tool") && joined.contains("web_search='disabled'"));
        assert!(joined.contains("-i image-1.png") && codex.arguments.last().unwrap() == "-");
        assert_eq!(codex.files[0].0, "image-1.png");
        assert!(String::from_utf8(codex.input).unwrap().starts_with("Be short.\n\nwho is this"));

        let grok = tool_run(Backend::GrokCli, &Prompt { model: "grok-4.7".into(), ..prompt(false) }).unwrap();
        assert!(grok.arguments.contains(&"--disable-web-search".to_owned()));
        assert!(grok.arguments.ends_with(&["-m".to_owned(), "grok-4.7".to_owned()]));

        let odd = Prompt { model: "x --dangerously-skip-permissions".into(), ..prompt(false) };
        assert!(tool_run(Backend::ClaudeCode, &odd).is_none());
        assert!(tool_run(Backend::ClaudeCode, &Prompt { act: true, ..odd }).is_none());
        assert!(tool_run(Backend::Anthropic, &prompt(false)).is_none());
    }

    #[test]
    fn a_tool_that_may_act_has_its_tools_and_its_own_review() {
        let servers = vec!["--restricted".to_owned(), "--strict-mcp-config".to_owned()];
        let acting = |backend, web| tool_run(backend, &Prompt { act: true, servers: servers.clone(), ..prompt(web) }).unwrap();
        let claude = acting(Backend::ClaudeCode, false);
        let joined = claude.arguments.join(" ");
        for needed in ["--permission-mode auto", "--permission-prompts none", "--append-system-prompt-file", "--tools Bash,PowerShell,Read --restricted"] {
            assert!(joined.contains(needed), "{needed}");
        }
        for gone in ["--system-prompt-file", "--allowedTools"] {
            assert!(!claude.arguments.iter().any(|argument| argument == gone), "{gone}");
        }
        assert!(!joined.contains("who is this"), "the question is not on the command line");
        let searching = acting(Backend::ClaudeCode, true).arguments.join(" ");
        assert!(searching.contains("--tools Bash,PowerShell,Read,WebSearch,WebFetch") && searching.contains("--allowedTools WebSearch,WebFetch"));
        let codex = acting(Backend::Codex, true).arguments.join(" ");
        assert!(codex.contains("--approve-for-me") && !codex.contains("--ignore-user-config") && !codex.contains("--disable shell_tool"));
        let grok = acting(Backend::GrokCli, true).arguments;
        assert!(grok.join(" ").contains("--permission-mode auto") && !grok.contains(&"--tools".to_owned()));
    }

    #[test]
    fn what_a_tool_printed_is_read_or_said_why_not() {
        let printed = b"{\"type\":\"system\"}\n{\"type\":\"result\",\"subtype\":\"success\",\"is_error\":false,\"result\":\"Red\"}\n";
        assert_eq!(read_tool(Backend::ClaudeCode, 0, printed, b""), Ok("Red".into()));
        let failed = b"{\"type\":\"result\",\"subtype\":\"success\",\"is_error\":true,\"result\":\"Not logged in\"}\n";
        assert_eq!(read_tool(Backend::ClaudeCode, 1, failed, b""), Err("Claude Code: Not logged in".into()));
        assert_eq!(read_tool(Backend::ClaudeCode, 1, b"", b"boom\n"), Err("Claude Code: boom".into()));
        assert_eq!(read_tool(Backend::Codex, 0, b"  answer\n", b"progress"), Ok("answer".into()));
        assert_eq!(
            read_tool(Backend::Codex, 1, b"", b"ERROR: You've hit your usage limit.\n"),
            Err("Codex: ERROR: You've hit your usage limit.".into())
        );
        assert_eq!(read_tool(Backend::GrokCli, 0, b"Three words here.\n", b""), Ok("Three words here.".into()));
        let preamble = b"I'll check whether that is true first.\n\nnah thats not true\n";
        assert_eq!(read_tool(Backend::GrokCli, 0, preamble, b""), Ok("nah thats not true".into()));
    }
}
