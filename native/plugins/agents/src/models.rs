//! The models each backend offers, for the page's dropdowns: asked of the
//! tool on this PC or of the API, and read here without a network so it is
//! tested.

use crate::backends::{self, Backend};
use serde_json::Value;
use std::collections::BTreeMap;

/// The most models listed, leaving room in a dropdown for its usual one and
/// one chosen before that is no longer listed.
const MOST: usize = 240;

/// Claude's models, as the newest Claude Code listed them on 2026-12-22:
/// shown until the one on this PC has listed its own, and [`with_newest`]
/// adds the ones it does not know yet.
const CLAUDE_CODE: &[&str] =
    &["claude-opus-5-6", "claude-opus-5-5", "claude-fable-5-2", "claude-sonnet-5-6", "claude-sonnet-5-5", "claude-haiku-5-5"];

/// What Claude Code is run with to list its models: a session with nothing
/// of the user's in it, asked only what it offers. No model is asked
/// anything, so it costs nothing.
const CLAUDE_ARGUMENTS: &[&str] = &[
    "-p",
    "--restricted",
    "--strict-mcp-config",
    "--no-session-persistence",
    "--permission-prompts",
    "none",
    "--tools",
    "",
    "--input-format",
    "stream-json",
    "--output-format",
    "stream-json",
    "--verbose",
];
const CLAUDE_INPUT: &[u8] = b"{\"type\":\"control_request\",\"request_id\":\"models\",\"request\":{\"subtype\":\"initialize\"}}\n";

/// The levels kept under this name are those of a tool's usual model.
/// Claude Code lists its usual one by it.
const USUAL: &str = "default";

/// What OpenCode is run with to say its settings, each source's: its list of
/// models names them only, and what is set up for each is here.
pub const OPENCODE_SETTINGS: &[&str] = &["debug", "config", "--standalone"];

/// How a backend's models are found.
pub enum Listing {
    /// Printed by its tool, run with these arguments and given this input.
    Printed { arguments: &'static [&'static str], input: &'static [u8] },
    /// Asked of the API: the address and the headers, with the key.
    Asked { url: &'static str, headers: Vec<(&'static str, String)> },
    /// Not without a key.
    NeedsKey,
}

pub fn listing(backend: Backend, key: Option<&str>) -> Listing {
    let bearer = |key: &str| vec![("Authorization", format!("Bearer {key}"))];
    match (backend, key) {
        (Backend::ClaudeCode, _) => Listing::Printed { arguments: CLAUDE_ARGUMENTS, input: CLAUDE_INPUT },
        (Backend::Codex, _) => Listing::Printed { arguments: &["debug", "models"], input: &[] },
        (Backend::GrokCli | Backend::AntigravityCli, _) => Listing::Printed { arguments: &["models"], input: &[] },
        // With a server of its own: the one it would start otherwise is the
        // user's to keep, and ends with the run.
        (Backend::OpenCode, _) => Listing::Printed { arguments: &["models", "--standalone"], input: &[] },
        // OpenRouter lists its models to anyone.
        (Backend::OpenRouter, key) => Listing::Asked {
            url: "https://openrouter.ai/api/v1/models",
            headers: key.map(bearer).unwrap_or_default(),
        },
        (_, None) => Listing::NeedsKey,
        (Backend::Anthropic, Some(key)) => Listing::Asked {
            url: "https://api.anthropic.com/v1/models?limit=1000",
            headers: vec![("x-api-key", key.to_owned()), ("anthropic-version", "2026-10-21".into())],
        },
        (Backend::OpenAi, Some(key)) => Listing::Asked { url: "https://api.openai.com/v1/models", headers: bearer(key) },
        (Backend::Xai, Some(key)) => Listing::Asked { url: "https://api.x.ai/v1/models", headers: bearer(key) },
        (Backend::Gemini, Some(key)) => Listing::Asked {
            url: "https://generativelanguage.googleapis.com/v1beta/models?pageSize=1000",
            headers: vec![("x-goog-api-key", key.to_owned())],
        },
    }
}

/// Whether a model's name is one a request can carry, one plain word, and a
/// dropdown can show.
pub fn plain(model: &str) -> bool {
    !model.is_empty()
        && model.len() <= 60
        && model.bytes().all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'/' | b':'))
}

/// The models in Claude Code's answer to [`CLAUDE_INPUT`], one of the events
/// it prints, one a line.
fn claude_listed(output: &[u8]) -> Vec<Value> {
    output
        .split(|byte| *byte == b'\n')
        .filter_map(|line| serde_json::from_slice::<Value>(line).ok())
        .find(|event| event["type"] == "control_response")
        .and_then(|event| event["response"]["response"]["models"].as_array().cloned())
        .unwrap_or_default()
}

/// The name of a model Claude Code listed: the one its short name stands
/// for today, so that a keyword keeps the model that was picked for it.
fn claude_name(model: &Value) -> Option<&str> {
    // `[1m]` at the end asks for a longer context, not another model.
    model["resolvedModel"].as_str().or_else(|| model["value"].as_str())?.split('[').next()
}

/// A Claude model's line and version: `opus`, 5 and 6 for
/// `claude-opus-5-6`, without the date some names end in.
fn claude_version(model: &str) -> Option<(&str, Vec<u32>)> {
    let (line, version) = model.strip_prefix("claude-")?.split_once('-')?;
    Some((line, version.split('-').map_while(|part| part.parse().ok().filter(|number| *number < 1000)).collect()))
}

/// Claude Code's `listed` models, with the ones known here that are newer
/// than any it lists of their line, each before those: Claude Code lists a
/// model only from the version released with it, but earlier ones run it
/// too. All those known here when it has listed none.
pub fn with_newest(mut listed: Vec<String>) -> Vec<String> {
    if listed.is_empty() {
        return CLAUDE_CODE.iter().map(|model| (*model).to_owned()).collect();
    }
    for newest in CLAUDE_CODE {
        let Some((line, version)) = claude_version(newest) else { continue };
        let same: Vec<(usize, Vec<u32>)> = listed
            .iter()
            .enumerate()
            .filter_map(|(at, model)| claude_version(model).filter(|(other, _)| *other == line).map(|(_, version)| (at, version)))
            .collect();
        if let Some((first, _)) = same.first()
            && same.iter().all(|(_, other)| *other < version)
        {
            listed.insert(*first, (*newest).to_owned());
        }
    }
    listed
}

/// The settings in what OpenCode printed for [`OPENCODE_SETTINGS`], the ones
/// that count most last. They can hold a key the user wrote there: only
/// names are read from them, and nothing of them is kept or logged.
pub fn opencode_documents(output: &[u8]) -> Vec<Value> {
    let sources = serde_json::from_slice::<Vec<Value>>(output).unwrap_or_default();
    sources.into_iter().filter(|source| source["type"] == "document").map(|mut source| source["info"].take()).collect()
}

/// The models in what a tool printed.
pub fn read_printed(backend: Backend, output: &[u8]) -> Vec<String> {
    let mut models: Vec<String> = match backend {
        // The ones its own picker shows first, not the older ones it keeps
        // under them.
        Backend::ClaudeCode => {
            let listed = claude_listed(output);
            let shown = listed.iter().filter(|model| model["overflow"] != true);
            shown.filter_map(claude_name).filter(|name| *name != USUAL).map(str::to_owned).collect()
        }
        // A JSON catalogue; the ones its own picker lists.
        Backend::Codex => serde_json::from_slice::<Value>(output)
            .ok()
            .and_then(|catalogue| catalogue["models"].as_array().cloned())
            .unwrap_or_default()
            .iter()
            .filter(|model| model["visibility"].as_str().is_none_or(|shown| shown == "list"))
            .filter_map(|model| model["slug"].as_str().or_else(|| model["id"].as_str()).map(str::to_owned))
            .collect(),
        // `* grok-4.7 (default)` and `- grok-4.6`, a line each.
        Backend::GrokCli => String::from_utf8_lossy(output)
            .lines()
            .filter_map(|line| {
                let line = line.trim();
                let rest = line.strip_prefix("* ").or_else(|| line.strip_prefix("- "))?;
                rest.split_whitespace().next().map(str::to_owned)
            })
            .collect(),
        // `gemini-4-neon-low<tab>Gemini 4 Neon (Low)`, a line each, a model
        // for each level of thinking: the page's Thinking picks the level.
        Backend::AntigravityCli => String::from_utf8_lossy(output)
            .lines()
            .filter_map(|line| {
                let (model, _) = line.trim().split_once('\t')?;
                let base = ["-low", "-medium", "-high", "-xhigh", "-max"].iter().find_map(|level| model.strip_suffix(level));
                Some(base.unwrap_or(model).to_owned())
            })
            .collect(),
        // `provider/model`, a line each.
        Backend::OpenCode => {
            String::from_utf8_lossy(output).lines().map(|line| line.trim().to_owned()).filter(|line| line.contains('/')).collect()
        }
        _ => Vec::new(),
    };
    tidy(&mut models);
    if backend == Backend::ClaudeCode && !models.is_empty() {
        models = with_newest(models);
    }
    models
}

/// The levels of thinking each of a tool's models takes, least first.
pub type Levels = BTreeMap<String, Vec<&'static str>>;

/// The levels of thinking each model in what a tool printed takes, for the
/// tools that say: Claude Code and Codex list them with each model, and the
/// Antigravity CLI lists a model for each. OpenCode's are in its settings.
pub fn read_levels(backend: Backend, output: &[u8]) -> Levels {
    let mut levels: Levels = BTreeMap::new();
    match backend {
        Backend::ClaudeCode => {
            for model in claude_listed(output) {
                let taken = model["supportedEffortLevels"].as_array().into_iter().flatten();
                let taken: Vec<&'static str> = taken.filter_map(|level| backends::level(level.as_str()?)).collect();
                if model["value"] == USUAL {
                    levels.insert(USUAL.to_owned(), taken.clone());
                }
                if let Some(name) = claude_name(&model) {
                    levels.insert(name.to_owned(), taken);
                }
            }
        }
        Backend::Codex => {
            let catalogue = serde_json::from_slice::<Value>(output).unwrap_or_default();
            for model in catalogue["models"].as_array().into_iter().flatten() {
                let Some(name) = model["slug"].as_str().or_else(|| model["id"].as_str()) else { continue };
                let taken = model["supported_reasoning_levels"].as_array().into_iter().flatten();
                let taken = taken.filter_map(|level| backends::level(level["effort"].as_str().or_else(|| level.as_str())?));
                levels.insert(name.to_owned(), taken.collect());
            }
        }
        Backend::AntigravityCli => {
            for line in String::from_utf8_lossy(output).lines() {
                let Some((model, _)) = line.trim().split_once('\t') else { continue };
                let split = model.rsplit_once('-').and_then(|(base, level)| Some((base, backends::level(level)?)));
                match split {
                    Some((base, level)) => levels.entry(base.to_owned()).or_default().push(level),
                    None => {
                        levels.entry(model.to_owned()).or_default();
                    }
                }
            }
        }
        // The variants set up for each model, by the names that are levels.
        Backend::OpenCode => {
            for document in opencode_documents(output) {
                for (provider, set) in document["providers"].as_object().into_iter().flatten() {
                    for (model, set) in set["models"].as_object().into_iter().flatten() {
                        let Some(variants) = set["variants"].as_array() else { continue };
                        let taken = variants.iter().filter(|variant| variant["disabled"] != true);
                        let taken = taken.filter_map(|variant| backends::level(variant["id"].as_str()?)).collect();
                        levels.insert(format!("{provider}/{model}"), taken);
                    }
                }
            }
        }
        _ => {}
    }
    levels.retain(|model, _| plain(model));
    for taken in levels.values_mut() {
        taken.sort_by_key(|level| backends::LEVELS.iter().position(|known| known == level));
        taken.dedup();
    }
    levels
}

/// The levels a tool's usual model takes: those it listed for it, or not
/// knowing which it is, those every model it listed with levels takes.
pub fn usual_levels(levels: &Levels) -> Option<Vec<&'static str>> {
    if let Some(usual) = levels.get(USUAL) {
        return Some(usual.clone());
    }
    let mut with = levels.values().filter(|taken| !taken.is_empty());
    let first = with.next()?.clone();
    Some(with.fold(first, |common, taken| common.into_iter().filter(|level| taken.contains(level)).collect()))
}

/// The models in an API's list, newest first where it says when each came.
pub fn read_asked(backend: Backend, body: &[u8]) -> Vec<String> {
    let Ok(value) = serde_json::from_slice::<Value>(body) else { return Vec::new() };
    let mut listed: Vec<(i64, String)> = match backend {
        Backend::Gemini => value["models"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|model| {
                model["supportedGenerationMethods"]
                    .as_array()
                    .is_some_and(|methods| methods.iter().any(|method| method == "generateContent"))
            })
            .filter_map(|model| model["name"].as_str()?.strip_prefix("models/").map(|name| (0, name.to_owned())))
            .collect(),
        _ => value["data"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|model| {
                let created = model["created"].as_i64().or_else(|| model["created_at"].as_i64()).unwrap_or(0);
                Some((created, model["id"].as_str()?.to_owned()))
            })
            .collect(),
    };
    // Only what writes text: an API lists its voices, pictures and
    // embeddings beside them.
    let writes = |name: &str| {
        let name = name.to_ascii_lowercase();
        let other = ["audio", "realtime", "tts", "transcribe", "whisper", "image", "imagine", "video", "embed", "moderation", "dall-e", "davinci", "babbage", "sora", "veo", "imagen", "aqa", "computer-use"];
        !other.iter().any(|kind| name.contains(kind))
    };
    listed.retain(|(_, name)| writes(name));
    if backend == Backend::OpenAi {
        listed.retain(|(_, name)| {
            name.starts_with("gpt-") || name.starts_with("chatgpt") || name.starts_with('o') && name[1..].starts_with(|c: char| c.is_ascii_digit())
        });
    }
    // Stable: an API that gives no dates keeps its own order.
    listed.sort_by_key(|(created, _)| std::cmp::Reverse(*created));
    let mut models: Vec<String> = listed.into_iter().map(|(_, name)| name).collect();
    if backend == Backend::OpenRouter {
        models.insert(0, "openrouter/auto".to_owned());
    }
    tidy(&mut models);
    models
}

/// Plain names only, each once, and not too many.
fn tidy(models: &mut Vec<String>) {
    let mut seen = std::collections::HashSet::new();
    models.retain(|model| plain(model) && seen.insert(model.clone()));
    models.truncate(MOST);
}

/// What a backend's dropdown lists: its usual one first, then `models`,
/// then `chosen` if it is no longer among them.
pub fn choices(backend: Backend, models: &[String], chosen: &str) -> Vec<String> {
    let usual = match backend.default_model() {
        "" => "Its usual one".to_owned(),
        model => format!("Usual: {model}"),
    };
    let mut choices = vec![usual];
    choices.extend(models.iter().cloned());
    if !chosen.is_empty() && !models.iter().any(|model| model == chosen) {
        choices.push(chosen.to_owned());
    }
    choices
}

/// The model a dropdown's `picked` option names; empty for the usual one.
pub fn picked(choices: &[String], picked: usize) -> Option<String> {
    match picked {
        0 => Some(String::new()),
        at => choices.get(at).cloned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_tools_lists_are_read() {
        let codex = br#"{"models":[{"slug":"gpt-6.3-astra","visibility":"list"},{"slug":"gpt-reserve","visibility":"hide"},{"slug":"gpt-6-sol"}]}"#;
        assert_eq!(read_printed(Backend::Codex, codex), ["gpt-6.3-astra", "gpt-6-sol"]);
        let grok = b"You are logged in with someone.\n\nDefault model: grok-4.7\n\nAvailable models:\n  * grok-4.7 (default)\n  - grok-4.6\n  - composer-2.5\n";
        assert_eq!(read_printed(Backend::GrokCli, grok), ["grok-4.7", "grok-4.6", "composer-2.5"]);
        let agy = b"Fetching available models...\ngemini-4-neon-high\tGemini 4 Neon (High)\ngemini-4-neon-low\tGemini 4 Neon (Low)\n\
gemini-pro-orchestrator\tOrchestrator (Carbon)\nclaude-opus-5-5-medium\tClaude Opus 5.5 (Medium)\n";
        assert_eq!(read_printed(Backend::AntigravityCli, agy), ["gemini-4-neon", "gemini-pro-orchestrator", "claude-opus-5-5"]);
        assert!(read_printed(Backend::Codex, b"not json").is_empty());
    }

    #[test]
    fn opencodes_models_and_what_is_set_up_for_them_are_read() {
        let printed = b"coral/deepseek-v4.1-flash-abliterated-value\r\nopencode/big-pickle\r\nloading models\r\n";
        assert_eq!(read_printed(Backend::OpenCode, printed), ["coral/deepseek-v4.1-flash-abliterated-value", "opencode/big-pickle"]);
        let settings = br#"[
            {"type":"document","path":"a","info":{"mcp":{"servers":{"probe":{"type":"local","command":["x"]}}}}},
            {"type":"document","path":"b","info":{"mcp":{"servers":{"probe":{},"notes":{}}},"providers":{
                "coral":{"settings":{"apiKey":"k"},"models":{
                    "deep":{"variants":[{"id":"max"},{"id":"none"},{"id":"own"},{"id":"high","disabled":true}]},
                    "plain":{}}}}}},
            {"type":"directory","path":"c"}]"#;
        let levels = read_levels(Backend::OpenCode, settings);
        assert_eq!(levels.get("coral/deep").unwrap(), &["none", "max"]);
        assert_eq!(levels.len(), 1, "one with no variants takes no level");
        assert_eq!(crate::servers::read_listed(Backend::OpenCode, settings), ["probe", "notes"]);
        assert!(read_levels(Backend::OpenCode, b"not json").is_empty());
    }

    /// What Claude Code 2.1.351 prints, cut to what is read, with another
    /// event first and a `[1m]`, which it may print too: it knows nothing
    /// after Opus 5.5 and Sonnet 5.5.
    const CLAUDE: &[u8] = br#"{"type":"system","subtype":"hook_started"}
{"type":"control_response","response":{"subtype":"success","request_id":"models","response":{"commands":[],"models":[
{"value":"default","resolvedModel":"claude-opus-5-5","supportedEffortLevels":["low","medium","high","xhigh","max"]},
{"value":"opus","resolvedModel":"claude-opus-5-5[1m]","supportedEffortLevels":["low","medium","high","xhigh","max"]},
{"value":"claude-fable-5-2","resolvedModel":"claude-fable-5-2","supportedEffortLevels":["low","medium","high","xhigh","max"]},
{"value":"sonnet","resolvedModel":"claude-sonnet-5-5","supportedEffortLevels":["low","medium","high","xhigh","max"]},
{"value":"haiku","resolvedModel":"claude-haiku-5-5","supportedEffortLevels":["low","medium","high","xhigh","max"]},
{"value":"claude-haiku-4-5-20251001","resolvedModel":"claude-haiku-4-5-20251001","overflow":true},
{"value":"claude-opus-4-6","resolvedModel":"claude-opus-4-6","overflow":true,"supportedEffortLevels":["low","medium","high","max"]}]}}}
"#;

    /// It prints each event on one line.
    fn claude() -> Vec<u8> {
        String::from_utf8_lossy(CLAUDE).replace(",\n", ",").replace("[\n", "[").into_bytes()
    }

    #[test]
    fn claude_code_lists_its_models_and_the_newest_are_added() {
        let listed = read_printed(Backend::ClaudeCode, &claude());
        assert_eq!(
            listed,
            ["claude-opus-5-6", "claude-opus-5-5", "claude-fable-5-2", "claude-sonnet-5-6", "claude-sonnet-5-5", "claude-haiku-5-5"]
        );
        assert!(read_printed(Backend::ClaudeCode, b"not json\n").is_empty(), "a run that listed none is no list");
        // Once it lists as new a model or a newer one, nothing is added.
        let newer = ["claude-opus-6", "claude-sonnet-5-6", "claude-haiku-5-5-20261007", "claude-fable-6-1"].map(str::to_owned).to_vec();
        assert_eq!(with_newest(newer.clone()), newer);
        // A line it does not list is not offered, as where an organisation
        // leaves it out.
        assert_eq!(with_newest(vec!["claude-haiku-5-5".into()]), ["claude-haiku-5-5"]);
        assert_eq!(with_newest(vec!["claude-opus-4-20250514".into()]), ["claude-opus-5-6", "claude-opus-4-20250514"]);
        // Until it has listed any, the ones known here.
        assert_eq!(with_newest(Vec::new()), CLAUDE_CODE);
    }

    #[test]
    fn claude_code_says_each_models_levels() {
        let levels = read_levels(Backend::ClaudeCode, &claude());
        assert_eq!(levels["claude-opus-4-6"], ["low", "medium", "high", "max"]);
        assert!(levels["claude-haiku-4-5-20251001"].is_empty(), "a model with no levels takes none");
        assert_eq!(usual_levels(&levels).unwrap(), ["low", "medium", "high", "xhigh", "max"], "its usual one's, not what all share");
        assert!(!levels.contains_key("claude-opus-5-6"), "one it does not know takes what Claude Code does");
    }

    #[test]
    fn the_tools_say_each_models_levels() {
        let codex = br#"{"models":[{"slug":"gpt-6.3-astra","supported_reasoning_levels":[{"effort":"low"},{"effort":"xhigh"},{"effort":"ultra"},{"effort":"odd"}]},
{"slug":"gpt-6-luna","supported_reasoning_levels":[{"effort":"low"},{"effort":"medium"},{"effort":"xhigh"}]}]}"#;
        let levels = read_levels(Backend::Codex, codex);
        assert_eq!(levels["gpt-6.3-astra"], ["low", "xhigh", "ultra"]);
        assert_eq!(usual_levels(&levels), Some(vec!["low", "xhigh"]));
        let agy = b"Fetching available models...\ngemini-4-neon-xhigh\tGemini Neon (XHigh)\ngemini-4-neon-low\tGemini Neon (Low)\n\
gemini-pro-orchestrator\tOrchestrator (Carbon)\nclaude-opus-5-5-medium\tClaude Opus 5.5 (Medium)\n";
        let levels = read_levels(Backend::AntigravityCli, agy);
        assert_eq!(levels["gemini-4-neon"], ["low", "xhigh"]);
        assert!(levels["gemini-pro-orchestrator"].is_empty(), "a model with no levels takes none");
        assert_eq!(levels["claude-opus-5-5"], ["medium"]);
        assert_eq!(usual_levels(&levels), Some(Vec::new()));
        assert!(read_levels(Backend::GrokCli, b"* grok-4.7\n").is_empty());
        assert_eq!(usual_levels(&BTreeMap::new()), None);
    }

    #[test]
    fn the_apis_lists_are_read_newest_first_and_text_only() {
        let openai = br#"{"data":[{"id":"gpt-5-mini","created":2},{"id":"gpt-image-1","created":9},{"id":"o4-mini","created":3},{"id":"text-embedding-3-large","created":5},{"id":"omni-moderation","created":4}]}"#;
        assert_eq!(read_asked(Backend::OpenAi, openai), ["o4-mini", "gpt-5-mini"]);
        let anthropic = br#"{"data":[{"id":"claude-opus-5-5","created_at":"2026"},{"id":"claude-haiku-5-5"}]}"#;
        assert_eq!(read_asked(Backend::Anthropic, anthropic), ["claude-opus-5-5", "claude-haiku-5-5"]);
        let gemini = br#"{"models":[{"name":"models/gemini-2.5-flash","supportedGenerationMethods":["generateContent"]},{"name":"models/text-embedding-004","supportedGenerationMethods":["embedContent"]}]}"#;
        assert_eq!(read_asked(Backend::Gemini, gemini), ["gemini-2.5-flash"]);
        let router = br#"{"data":[{"id":"a/old","created":1},{"id":"b/new","created":2},{"id":"bad name","created":3}]}"#;
        assert_eq!(read_asked(Backend::OpenRouter, router), ["openrouter/auto", "b/new", "a/old"]);
        assert!(read_asked(Backend::Xai, b"<html>").is_empty());
    }

    #[test]
    fn a_dropdown_has_the_usual_one_and_keeps_what_was_chosen() {
        let models = vec!["grok-4.7".to_owned(), "grok-4.6".to_owned()];
        let listed = choices(Backend::GrokCli, &models, "grok-old");
        assert_eq!(listed, ["Its usual one", "grok-4.7", "grok-4.6", "grok-old"]);
        assert_eq!(choices(Backend::Xai, &[], "")[0], "Usual: grok-4");
        assert_eq!(picked(&listed, 0), Some(String::new()));
        assert_eq!(picked(&listed, 2), Some("grok-4.6".into()));
        assert_eq!(picked(&listed, 9), None);
        assert!(matches!(listing(Backend::Anthropic, None), Listing::NeedsKey));
        assert!(matches!(listing(Backend::OpenRouter, None), Listing::Asked { .. }));
        assert!(!plain("x --flag") && plain("anthropic/claude-opus-5-5"));
    }
}
