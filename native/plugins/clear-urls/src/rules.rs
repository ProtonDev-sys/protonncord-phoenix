//! The ClearURLs catalogue and what it does to a message: the providers'
//! regexes, compiled once, and the cleaning of each link.

use protonncord_plugin_kit::{outside_code, serde_json};
use regex::{Regex, RegexBuilder};
use serde::{
    Deserialize, Deserializer,
    de::{MapAccess, Visitor},
};
use std::{borrow::Cow, fmt, sync::{LazyLock, OnceLock}};
use url::{Url, form_urlencoded};

/// A link in a message, as the original's `MESSAGE_URL_REGEX` finds it.
static MESSAGE_URL: LazyLock<Regex> = LazyLock::new(|| {
    RegexBuilder::new(r#"(?i)https?://[^\s<]+[^<.,:;"'>)|\]\s]"#)
        .dfa_size_limit(4 * 1024)
        .build()
        .expect("the link pattern compiles")
});

/// Trackers the catalogue does not have, cleaned whichever rules are in
/// use, in the catalogue's form: Spotify's `si`.
const OURS: &str = r#"{"providers":{
"spotify":{"urlPattern":"^https?:\\/\\/open\\.spotify\\.com","rules":["si"]}
}}"#;

/// What is used until a catalogue has loaded: the common trackers, in the
/// catalogue's own form and taken from it.
pub const BUILT_IN: &str = r#"{"providers":{
"globalRules":{"urlPattern":".*","rules":[
  "(?:%3F)?utm(?:_[a-z_]*)?","(?:%3F)?mtm(?:_[a-z_]*)?","(?:%3F)?ga_[a-z_]+","(?:%3F)?_ga","(?:%3F)?_gl",
  "(?:%3F)?yclid","(?:%3F)?_openstat","(?:%3F)?fb_action_(?:types|ids)","(?:%3F)?fb_(?:source|ref)",
  "(?:%3F)?fbclid","(?:%3F)?action_(?:object|type|ref)_map","(?:%3F)?gs_l","(?:%3F)?mkt_tok",
  "(?:%3F)?hmb_(?:campaign|medium|source)","(?:%3F)?gclid","(?:%3F)?dclid","(?:%3F)?srsltid",
  "(?:%3F)?msclkid","(?:%3F)?twclid","(?:%3F)?mc_(?:eid|cid|tc)","(?:%3F)?_hsenc",
  "(?:%3F)?__hs(?:sc|tc|fp)","(?:%3F)?hsCtaTracking","(?:%3F)?oly_(?:anon|enc)_id",
  "(?:%3F)?rb_clickid","(?:%3F)?s_cid","(?:%3F)?vero_(?:conv|id)","(?:%3F)?wickedid"],
  "exceptions":["^https?:\\/\\/(?:[a-z0-9-]+\\.)*?github\\.com","^https?:\\/\\/accounts.google(?:\\.[a-z]{2,}){1,}"]},
"youtube":{"urlPattern":"^https?:\\/\\/(?:[a-z0-9-]+\\.)*?(?:youtube\\.com|youtu\\.be)",
  "rules":["feature","gclid","kw","si","pp"],
  "exceptions":["^https?:\\/\\/(?:[a-z0-9-]+\\.)*?youtube\\.com\\/signin\\?.*?"]},
"instagram":{"urlPattern":"^https?:\\/\\/(?:[a-z0-9-]+\\.)*?instagram\\.com","rules":["igshid","igsh"]},
"twitter":{"urlPattern":"^https?:\\/\\/(?:[a-z0-9-]+\\.)*?(?:twitter|x)\\.com",
  "rules":["(?:ref_?)?src","s","cn","ref_url","t"],
  "exceptions":["^https?:\\/\\/twitter.com\\/i\\/redirect"]},
"amazon":{"urlPattern":"^https?:\\/\\/(?:[a-z0-9-]+\\.)*?amazon(?:\\.[a-z]{2,}){1,}",
  "rules":["p[fd]_rd_[a-z]*","qid","sr","srs","__mk_[a-z]{1,3}_[a-z]{1,3}","ref_?","crid","sprefix",
    "dchild","linkCode","creativeASIN","ascsubtag","content-id"],
  "rawRules":["\\/ref=[^/?]*"],
  "exceptions":["^https?:\\/\\/(?:[a-z0-9-]+\\.)*?amazon(?:\\.[a-z]{2,}){1,}\\/gp\\/.*?(?:redirector.html|cart\\/ajax-update.html|video\\/api\\/)"]}
}}"#;

/// Compiled rules for a single provider, built lazily on first URL match so
/// the ~250 catalogue providers that never match stay as tiny raw strings
/// instead of ~1,500 resident Regex DFAs.
struct CompiledRules {
    /// Combined query parameter regex `^(?:r1|r2|...)$` (falls back to
    /// individual regexes only if combining ever exceeds the size limit).
    rules_combined: Option<Regex>,
    rules_fallback: Vec<Regex>,
    raw_rules: Vec<Regex>,
    exceptions_combined: Option<Regex>,
    exceptions_fallback: Vec<Regex>,
}

/// One provider's rules.
struct Provider {
    url_pattern: Regex,
    rule_patterns: Box<[Box<str>]>,
    raw_rule_patterns: Box<[Box<str>]>,
    exception_patterns: Box<[Box<str>]>,
    compiled: OnceLock<CompiledRules>,
}

impl Provider {
    fn compiled(&self) -> &CompiledRules {
        self.compiled.get_or_init(|| {
            let (rules_combined, rules_fallback) = compile_combined(&self.rule_patterns, true);
            let raw_rules = self
                .raw_rule_patterns
                .iter()
                .filter_map(|p| compile(p))
                .collect();
            let (exceptions_combined, exceptions_fallback) =
                compile_combined(&self.exception_patterns, false);
            CompiledRules {
                rules_combined,
                rules_fallback,
                raw_rules,
                exceptions_combined,
                exceptions_fallback,
            }
        })
    }
}

/// A compiled catalogue.
pub struct Rules {
    providers: Vec<Provider>,
    /// How many `rules` and `rawRules` compiled.
    pub count: usize,
    /// How many patterns did not compile and were left out.
    pub skipped: usize,
}

#[derive(Deserialize)]
struct RawCatalogue {
    providers: Ordered,
}

/// The providers in the order the catalogue lists them, which is the order
/// they apply in.
struct Ordered(Vec<RawProvider>);

impl<'de> Deserialize<'de> for Ordered {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Providers;
        impl<'de> Visitor<'de> for Providers {
            type Value = Ordered;
            fn expecting(&self, formatter: &mut fmt::Formatter) -> fmt::Result {
                formatter.write_str("an object of providers")
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Ordered, A::Error> {
                let mut providers = Vec::new();
                while let Some((_, provider)) = map.next_entry::<String, RawProvider>()? {
                    providers.push(provider);
                }
                Ok(Ordered(providers))
            }
        }
        deserializer.deserialize_map(Providers)
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawProvider {
    url_pattern: String,
    #[serde(default)]
    rules: Vec<String>,
    #[serde(default)]
    raw_rules: Vec<String>,
    #[serde(default)]
    exceptions: Vec<String>,
}

/// A JavaScript `i` pattern as a compact Rust regex, if it compiles.
/// Pure-ASCII patterns try `unicode(false)` first to skip Unicode case-folding
/// tables, falling back to `unicode(true)` if needed for UTF-8 character classes.
fn compile(pattern: &str) -> Option<Regex> {
    let ascii = pattern.is_ascii() && !pattern.contains("\\p") && !pattern.contains("\\P");
    if ascii
        && let Ok(regex) = RegexBuilder::new(pattern)
            .case_insensitive(true)
            .unicode(false)
            .dfa_size_limit(4 * 1024)
            .build()
    {
        return Some(regex);
    }
    RegexBuilder::new(pattern)
        .case_insensitive(true)
        .dfa_size_limit(4 * 1024)
        .build()
        .ok()
}

fn compile_combined(patterns: &[Box<str>], whole: bool) -> (Option<Regex>, Vec<Regex>) {
    if patterns.is_empty() {
        return (None, Vec::new());
    }
    let mut joined = String::new();
    if whole {
        joined.push_str("^(?:");
    } else {
        joined.push_str("(?:");
    }
    for (index, pattern) in patterns.iter().enumerate() {
        if index > 0 {
            joined.push('|');
        }
        joined.push_str("(?:");
        joined.push_str(pattern);
        joined.push(')');
    }
    if whole {
        joined.push_str(")$");
    } else {
        joined.push(')');
    }
    if let Some(regex) = compile(&joined) {
        return (Some(regex), Vec::new());
    }
    let fallback = patterns
        .iter()
        .filter_map(|pattern| {
            if whole {
                compile(&format!("^(?:{pattern})$"))
            } else {
                compile(pattern)
            }
        })
        .collect();
    (None, fallback)
}

impl Rules {
    /// Compiles a catalogue in ClearURLs' `data.min.json` form. A catalogue
    /// that is not that form, or has no provider, is refused whole; a
    /// pattern that does not compile is left out and counted.
    pub fn parse(json: &[u8]) -> Result<Self, String> {
        let raw: RawCatalogue = serde_json::from_slice(json).map_err(|error| error.to_string())?;
        let mut rules = Self { providers: Vec::with_capacity(raw.providers.0.len() + 1), count: 0, skipped: 0 };
        for provider in raw.providers.0 {
            rules.push(provider);
        }
        if rules.providers.is_empty() {
            return Err("no providers".to_owned());
        }
        // Ours are not the catalogue's, so are left out of its counts.
        let (count, skipped) = (rules.count, rules.skipped);
        let ours: RawCatalogue = serde_json::from_str(OURS).expect("our rules are a catalogue");
        for provider in ours.providers.0 {
            rules.push(provider);
        }
        (rules.count, rules.skipped) = (count, skipped);
        Ok(rules)
    }

    /// Validates a provider and keeps only its `url_pattern` compiled up front;
    /// its rules, raw rules and exceptions compile lazily on first match.
    fn push(&mut self, provider: RawProvider) {
        let Some(url_pattern) = compile(&provider.url_pattern) else {
            self.skipped += 1 + provider.rules.len() + provider.raw_rules.len() + provider.exceptions.len();
            return;
        };
        let mut keep = |patterns: Vec<String>, whole: bool| -> Box<[Box<str>]> {
            let valid: Vec<Box<str>> = patterns
                .iter()
                .filter(|pattern| {
                    if whole {
                        compile(&format!("^(?:{pattern})$")).is_some()
                    } else {
                        compile(pattern).is_some()
                    }
                })
                .map(|pattern| pattern.as_str().into())
                .collect();
            self.skipped += patterns.len() - valid.len();
            valid.into_boxed_slice()
        };
        let rule_patterns = keep(provider.rules, true);
        let raw_rule_patterns = keep(provider.raw_rules, false);
        let exception_patterns = keep(provider.exceptions, false);
        self.count += rule_patterns.len() + raw_rule_patterns.len();
        self.providers.push(Provider {
            url_pattern,
            rule_patterns,
            raw_rule_patterns,
            exception_patterns,
            compiled: OnceLock::new(),
        });
    }

    /// The built-in rules.
    pub fn built_in() -> Self {
        Self::parse(BUILT_IN.as_bytes()).expect("the built-in rules compile")
    }

    /// `link` without its tracking, or `None` when there is none or the
    /// link does not parse.
    pub fn clean_url(&self, link: &str) -> Option<String> {
        let mut url = Url::parse(link).ok()?;
        let original = url.as_str().to_owned();
        for provider in &self.providers {
            let href = url.as_str();
            if !provider.url_pattern.is_match(href) {
                continue;
            }
            let compiled = provider.compiled();
            let excepted = compiled
                .exceptions_combined
                .as_ref()
                .is_some_and(|exception| exception.is_match(href))
                || compiled
                    .exceptions_fallback
                    .iter()
                    .any(|exception| exception.is_match(href));
            if excepted {
                continue;
            }
            let mut cleaned = Cow::Borrowed(href);
            for raw in &compiled.raw_rules {
                if let Cow::Owned(changed) = raw.replace_all(&cleaned, "") {
                    cleaned = Cow::Owned(changed);
                }
            }
            if let Cow::Owned(cleaned) = cleaned {
                url = Url::parse(&cleaned).ok()?;
                if !matches!(url.scheme(), "http" | "https") {
                    return None;
                }
            }
            strip_parameters(&mut url, compiled.rules_combined.as_ref(), &compiled.rules_fallback);
        }
        (url.as_str() != original).then(|| url.into())
    }

    /// `text` with every link outside code cleaned; the rest is kept as it is.
    pub fn clean_text(&self, text: &str) -> String {
        outside_code(text, |part| {
            MESSAGE_URL
                .replace_all(part, |found: &regex::Captures<'_>| {
                    self.clean_url(&found[0]).unwrap_or_else(|| found[0].to_owned())
                })
                .into_owned()
        })
    }
}

/// Removes each query parameter whose name a rule matches. The parameters
/// kept stay as they were written.
fn strip_parameters(url: &mut Url, combined: Option<&Regex>, fallback: &[Regex]) {
    if combined.is_none() && fallback.is_empty() {
        return;
    }
    let Some(query) = url.query().map(str::to_owned) else { return };
    let mut removed = false;
    let kept: Vec<&str> = query
        .split('&')
        .filter(|pair| {
            if pair.is_empty() {
                return false;
            }
            let name = form_urlencoded::parse(pair.as_bytes()).next().map(|(name, _)| name).unwrap_or_default();
            let tracking = combined.is_some_and(|rule| rule.is_match(&name))
                || fallback.iter().any(|rule| rule.is_match(&name));
            removed |= tracking;
            !tracking
        })
        .collect();
    if removed {
        let query = kept.join("&");
        url.set_query((!query.is_empty()).then_some(query.as_str()));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Providers as ClearURLs' `data.min.json` has them.
    const CATALOGUE: &str = r#"{"providers":{
"globalRules":{"urlPattern":".*","completeProvider":false,
  "rules":["(?:%3F)?utm(?:_[a-z_]*)?","(?:%3F)?fbclid","(?:%3F)?gclid","(?:%3F)?mc_eid"],
  "referralMarketing":[],"rawRules":[],
  "exceptions":["^https?:\\/\\/[^/]+/[^/]+/[^/]+/-/(?:issues|merge_requests)\\/\\d+"],
  "redirections":[],"forceRedirection":false},
"amazon":{"urlPattern":"^https?:\\/\\/(?:[a-z0-9-]+\\.)*?amazon(?:\\.[a-z]{2,}){1,}","completeProvider":false,
  "rules":["p[fd]_rd_[a-z]*","qid","sr","srs","__mk_[a-z]{1,3}_[a-z]{1,3}","spIA","ms3_c","[a-z%0-9]*ie","refRID","colii?d","[^a-z%0-9]adId","qualifier","_encoding","smid","field-lbr_brands_browse-bin","ref_?","th","sprefix","crid","keywords","cv_ct_[a-z]+","linkCode","creativeASIN","ascsubtag","aaxitk","hsa_cr_id","sb-ci-[a-z]+","rnid","dchild","camp","creative","s"],
  "referralMarketing":["tag","ascsubtag"],
  "rawRules":["\\/ref=[^/?]*"],
  "exceptions":["^https?:\\/\\/(?:[a-z0-9-]+\\.)*?amazon(?:\\.[a-z]{2,}){1,}\\/gp\\/.*?(?:redirector.html|cart\\/ajax-update.html|video\\/api\\/)","^https?:\\/\\/(?:[a-z0-9-]+\\.)*?amazon(?:\\.[a-z]{2,}){1,}\\/(?:hz\\/reviews-render\\/ajax\\/|message-us\\?|s\\?.*?(?:&|\\?)k=)"],
  "redirections":["^https?:\\/\\/(?:[a-z0-9-]+\\.)*?amazon(?:\\.[a-z]{2,}){1,}.*?(?:\\/gp\\/redirect\\.html)?.*?(?:&|\\?)location=([^&]+)"],
  "forceRedirection":false},
"youtube":{"urlPattern":"^https?:\\/\\/(?:[a-z0-9-]+\\.)*?(youtube\\.com|youtu\\.be)","completeProvider":false,
  "rules":["feature","gclid","kw","si","pp"],"referralMarketing":[],"rawRules":[],
  "exceptions":["^https?:\\/\\/(?:[a-z0-9-]+\\.)*?youtube\\.com\\/signin\\?.*?"],
  "redirections":["^https?:\\/\\/(?:[a-z0-9-]+\\.)*?youtube\\.com\\/redirect?.*?q=([^&]+)"],"forceRedirection":false},
"broken":{"urlPattern":"^https?:\\/\\/broken\\.example","rules":["(?<=a)b","ok"]}
}}"#;

    fn rules() -> Rules {
        Rules::parse(CATALOGUE.as_bytes()).unwrap()
    }

    #[test]
    fn youtube_share_links_lose_si() {
        let rules = rules();
        assert_eq!(
            rules.clean_text("look https://youtu.be/dQw4w9WgXcQ?si=AbCdEf123 now"),
            "look https://youtu.be/dQw4w9WgXcQ now"
        );
        assert_eq!(
            rules.clean_text("https://www.youtube.com/watch?v=dQw4w9WgXcQ&si=x1&t=42"),
            "https://www.youtube.com/watch?v=dQw4w9WgXcQ&t=42"
        );
    }

    #[test]
    fn amazon_links_lose_raw_rules_and_parameters() {
        let rules = rules();
        assert_eq!(
            rules.clean_text(
                "https://www.amazon.com/Some-Product/dp/B0ABCDEF12/ref=sr_1_3?crid=2XYZ&keywords=widget&qid=1700000000&sprefix=wid%2Caps%2C150&sr=8-3&tag=friend-20"
            ),
            "https://www.amazon.com/Some-Product/dp/B0ABCDEF12?tag=friend-20"
        );
    }

    #[test]
    fn exceptions_are_left_alone() {
        let rules = rules();
        let link = "https://www.amazon.de/gp/redirector.html/ref=x?location=y&qid=1";
        assert_eq!(rules.clean_url(link), None);
        let link = "https://www.youtube.com/signin?si=1&utm_source=x";
        // The YouTube exception keeps `si`, but the global rules still apply.
        assert_eq!(rules.clean_url(link).as_deref(), Some("https://www.youtube.com/signin?si=1"));
    }

    #[test]
    fn global_rules_apply_everywhere_and_case_does_not_matter() {
        let rules = rules();
        assert_eq!(
            rules.clean_url("https://example.com/a?UTM_Source=news&id=7&fbclid=abc#top").as_deref(),
            Some("https://example.com/a?id=7#top")
        );
        assert_eq!(rules.clean_url("https://example.com/a?utm_medium=x").as_deref(), Some("https://example.com/a"));
    }

    #[test]
    fn links_in_code_are_left_alone() {
        let rules = rules();
        let text = "`https://youtu.be/a?si=1` and ```\nhttps://youtu.be/b?si=2\n``` but https://youtu.be/c?si=3";
        assert_eq!(rules.clean_text(text), "`https://youtu.be/a?si=1` and ```\nhttps://youtu.be/b?si=2\n``` but https://youtu.be/c");
    }

    #[test]
    fn everything_else_is_kept_byte_for_byte() {
        let rules = rules();
        // Unchanged links keep their spelling, even where a parser would
        // write them otherwise.
        let text = "HTTPS://Example.com/a b?x=1 <https://example.com/%7e?q=a+b>, (https://youtu.be/x?si=1).";
        assert_eq!(rules.clean_text(text), "HTTPS://Example.com/a b?x=1 <https://example.com/%7e?q=a+b>, (https://youtu.be/x).");
        // Kept parameters stay as written.
        assert_eq!(
            rules.clean_url("https://example.com/?q=a+b&utm_source=x&r=%2F").as_deref(),
            Some("https://example.com/?q=a+b&r=%2F")
        );
        assert_eq!(rules.clean_text("no links here"), "no links here");
    }

    #[test]
    fn patterns_that_do_not_compile_are_skipped_and_counted() {
        let rules = rules();
        assert_eq!(rules.skipped, 1);
        assert_eq!(rules.clean_url("https://broken.example/?ok=1&keep=2").as_deref(), Some("https://broken.example/?keep=2"));
        assert!(Rules::parse(br#"{"providers":{}}"#).is_err());
        assert!(Rules::parse(br#"{"providers":{"a":{"rules":[]}}}"#).is_err());
        assert!(Rules::parse(b"not json").is_err());
    }

    #[test]
    fn spotify_is_cleaned_whatever_the_catalogue() {
        let rules = Rules::parse(br#"{"providers":{"a":{"urlPattern":"^https://a\\.example","rules":["x"]}}}"#).unwrap();
        assert_eq!(rules.count, 1);
        assert_eq!(
            rules.clean_url("https://open.spotify.com/track/1?si=abc").as_deref(),
            Some("https://open.spotify.com/track/1")
        );
    }

    #[test]
    fn the_built_in_rules_cover_the_common_trackers() {
        let rules = Rules::built_in();
        assert_eq!(rules.skipped, 0);
        assert_eq!(
            rules.clean_url("https://open.spotify.com/track/4uLU6hMCjMI75M1A2tKUQC?si=abc123").as_deref(),
            Some("https://open.spotify.com/track/4uLU6hMCjMI75M1A2tKUQC")
        );
        assert_eq!(
            rules.clean_url("https://www.instagram.com/p/Cxyz/?igsh=MWQ1ZGUxMzBkMA==").as_deref(),
            Some("https://www.instagram.com/p/Cxyz/")
        );
        assert_eq!(
            rules.clean_url("https://shop.example/item?gclid=1&mc_eid=2&utm_campaign=3&size=9").as_deref(),
            Some("https://shop.example/item?size=9")
        );
    }
}
