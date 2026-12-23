//! The ClearURLs catalogue and what it does to a message.
//!
//! The catalogue is some 200 sites and 1,000 regexes, of which a link needs
//! a handful. They are kept as they are written, in under 100 KB, and those
//! a link needs are compiled for it: a few milliseconds, once for a message
//! with a link in it, instead of a megabyte held all day.

use protonncord_plugin_kit::{outside_code, serde_json};
use regex::{Regex, RegexBuilder};
use serde::{
    Deserialize, Deserializer,
    de::{IgnoredAny, MapAccess, Visitor},
};
use std::{borrow::Cow, fmt, sync::LazyLock};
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

/// A catalogue: each site's rules, in the order they apply in.
pub struct Rules {
    providers: Vec<Provider>,
}

#[derive(Deserialize)]
struct Catalogue {
    providers: Ordered,
}

/// The providers in the order the catalogue lists them, which is the order
/// they apply in.
struct Ordered(Vec<Provider>);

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
                while let Some((_, provider)) = map.next_entry::<IgnoredAny, Provider>()? {
                    providers.push(provider);
                }
                Ok(Ordered(providers))
            }
        }
        deserializer.deserialize_map(Providers)
    }
}

/// One site's rules, as the catalogue writes them.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Provider {
    url_pattern: Box<str>,
    #[serde(default)]
    rules: Box<[Box<str>]>,
    #[serde(default)]
    raw_rules: Box<[Box<str>]>,
    #[serde(default)]
    exceptions: Box<[Box<str>]>,
}

impl Provider {
    /// Whether these are rules for the link `href`.
    fn is_for(&self, href: &str) -> bool {
        site(&self.url_pattern).is_none_or(|site| href.contains(site))
            && compile(&self.url_pattern).is_some_and(|pattern| pattern.is_match(href))
            && !self.exceptions.iter().any(|exception| compile(exception).is_some_and(|pattern| pattern.is_match(href)))
    }
}

/// The name every link that `pattern` matches has in its address, where how
/// the catalogue writes its patterns shows one: `amazon` for
/// `^https?:\/\/(?:[a-z0-9-]+\.)*?amazon(?:\.[a-z]{2,}){1,}`. It tells
/// most sites apart without a regex.
fn site(pattern: &str) -> Option<&str> {
    let rest = pattern.strip_prefix(r"^https?:\/\/")?;
    let rest = rest.strip_prefix(r"(?:[a-z0-9-]+\.)*?").unwrap_or(rest);
    let end = rest.find(|letter: char| !letter.is_ascii_lowercase() && !letter.is_ascii_digit() && letter != '-').unwrap_or(rest.len());
    let (name, after) = rest.split_at(end);
    // A choice may be of another name, and a last letter may be optional.
    (!name.is_empty() && !pattern.contains('|') && !after.starts_with(['?', '*', '{'])).then_some(name)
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

impl Rules {
    /// Reads a catalogue in ClearURLs' `data.min.json` form. One that is not
    /// that form, or has no provider, is refused whole; a pattern in it that
    /// Rust's regexes cannot be is passed over when its turn comes.
    pub fn parse(json: &[u8]) -> Result<Self, String> {
        let catalogue: Catalogue = serde_json::from_slice(json).map_err(|error| error.to_string())?;
        let mut providers = catalogue.providers.0;
        if providers.is_empty() {
            return Err("no providers".to_owned());
        }
        let ours: Catalogue = serde_json::from_str(OURS).expect("our rules are a catalogue");
        providers.extend(ours.providers.0);
        providers.shrink_to_fit();
        Ok(Self { providers })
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
            // Most rules name a parameter to take out.
            if url.query().is_none() && provider.raw_rules.is_empty() {
                continue;
            }
            let href = url.as_str();
            if !provider.is_for(href) {
                continue;
            }
            let mut cleaned = Cow::Borrowed(href);
            for raw in provider.raw_rules.iter().filter_map(|pattern| compile(pattern)) {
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
            strip_parameters(&mut url, &provider.rules);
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

/// Removes each query parameter whose name one of `rules` matches. The
/// parameters kept stay as they were written.
fn strip_parameters(url: &mut Url, rules: &[Box<str>]) {
    let Some(query) = url.query().map(str::to_owned) else { return };
    let name = |pair: &str| form_urlencoded::parse(pair.as_bytes()).next().map(|(name, _)| name.into_owned()).unwrap_or_default();
    let mut pairs: Vec<(String, &str)> = query.split('&').filter(|pair| !pair.is_empty()).map(|pair| (name(pair), pair)).collect();
    let before = pairs.len();
    for rule in rules {
        if pairs.is_empty() {
            break;
        }
        if let Some(rule) = compile(&format!("^(?:{rule})$")) {
            pairs.retain(|(name, _)| !rule.is_match(name));
        }
    }
    if pairs.len() < before {
        let query = pairs.iter().map(|(_, pair)| *pair).collect::<Vec<_>>().join("&");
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
    fn patterns_that_do_not_compile_are_passed_over() {
        let rules = rules();
        assert_eq!(rules.clean_url("https://broken.example/?ok=1&keep=2").as_deref(), Some("https://broken.example/?keep=2"));
        assert!(Rules::parse(br#"{"providers":{}}"#).is_err());
        assert!(Rules::parse(br#"{"providers":{"a":{"rules":[]}}}"#).is_err());
        assert!(Rules::parse(b"not json").is_err());
    }

    #[test]
    fn a_site_is_told_by_its_name() {
        assert_eq!(site(r"^https?:\/\/(?:[a-z0-9-]+\.)*?amazon(?:\.[a-z]{2,}){1,}"), Some("amazon"));
        assert_eq!(site(r"^https?:\/\/open\.spotify\.com"), Some("open"));
        // The "u" of "colou?r" may be missing, and so its name.
        for pattern in [".*", r"^https?:\/\/(?:www\.)?a\.b", r"^https?:\/\/colou?r\.example", r"^https?:\/\/a\.b|^https?:\/\/c\.d"] {
            assert_eq!(site(pattern), None, "{pattern}");
        }
    }

    #[test]
    fn spotify_is_cleaned_whatever_the_catalogue() {
        let rules = Rules::parse(br#"{"providers":{"a":{"urlPattern":"^https://a\\.example","rules":["x"]}}}"#).unwrap();
        assert_eq!(
            rules.clean_url("https://open.spotify.com/track/1?si=abc").as_deref(),
            Some("https://open.spotify.com/track/1")
        );
    }

    #[test]
    fn the_built_in_rules_cover_the_common_trackers() {
        let rules = Rules::built_in();
        for provider in &rules.providers {
            for pattern in provider.rules.iter().chain(&provider.raw_rules).chain(&provider.exceptions).chain([&provider.url_pattern]) {
                assert!(compile(pattern).is_some(), "{pattern}");
            }
        }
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
