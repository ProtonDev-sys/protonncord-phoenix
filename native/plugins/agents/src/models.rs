//! The models each backend offers, for the page's dropdowns: asked of the
//! tool on this PC or of the API, and read here without a network so it is
//! tested.

use crate::backends::{self, Backend};
use serde_json::Value;
use std::collections::BTreeMap;

/// The most models listed, leaving room in a dropdown for its usual one and
/// one chosen before that is no longer listed.
const MOST: usize = 240;

/// Claude Code's models: it cannot list them.
pub const CLAUDE_CODE: &[&str] = &["claude-opus-5-5", "claude-sonnet-5-5", "claude-haiku-5-5", "claude-fable-5-2"];

/// How a backend's models are found.
pub enum Listing {
    /// Known here.
    Known(&'static [&'static str]),
    /// Printed by its tool, run with these arguments.
    Printed(&'static [&'static str]),
    /// Asked of the API: the address and the headers, with the key.
    Asked { url: &'static str, headers: Vec<(&'static str, String)> },
    /// Not without a key.
    NeedsKey,
}

pub fn listing(backend: Backend, key: Option<&str>) -> Listing {
    let bearer = |key: &str| vec![("Authorization", format!("Bearer {key}"))];
    match (backend, key) {
        (Backend::ClaudeCode, _) => Listing::Known(CLAUDE_CODE),
        (Backend::Codex, _) => Listing::Printed(&["debug", "models"]),
        (Backend::GrokCli, _) => Listing::Printed(&["models"]),
        (Backend::AntigravityCli, _) => Listing::Printed(&["models"]),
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

/// The models in what a tool printed.
pub fn read_printed(backend: Backend, output: &[u8]) -> Vec<String> {
    let mut models: Vec<String> = match backend {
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
        _ => Vec::new(),
    };
    tidy(&mut models);
    models
}

/// The levels of thinking each of a tool's models takes, least first.
pub type Levels = BTreeMap<String, Vec<&'static str>>;

/// The levels of thinking each model in what a tool printed takes, for the
/// tools that say: Codex lists them with each model, and the Antigravity
/// CLI lists a model for each.
pub fn read_levels(backend: Backend, output: &[u8]) -> Levels {
    let mut levels: Levels = BTreeMap::new();
    match backend {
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
        _ => {}
    }
    levels.retain(|model, _| plain(model));
    for taken in levels.values_mut() {
        taken.sort_by_key(|level| backends::LEVELS.iter().position(|known| known == level));
        taken.dedup();
    }
    levels
}

/// The levels a tool's usual model takes, not knowing which it is: those
/// every model it listed with levels takes.
pub fn usual_levels(levels: &Levels) -> Option<Vec<&'static str>> {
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
