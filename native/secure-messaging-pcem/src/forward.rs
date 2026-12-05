//! The text of a forwarded copy.
//!
//! A message forwarded into a protected conversation is sent as a new
//! encrypted message whose text starts with a readable header naming who
//! wrote the original and when, as the ProtonnCord Electron client writes
//! and reads it. The attribution is a claim of the forwarding sender,
//! authenticated as theirs; it is not a signature of the original author.

use serde_json::Value;

const PREFIX: &str = "**Forwarded copy from ";
/// The longest header the old client reads, in UTF-16 units.
const MAX_HEADER: usize = 260;
/// The longest name shown for an author, a user, a role or a channel.
const MAX_LABEL: usize = 96;
/// The most text taken from a message's embeds.
const MAX_EMBED_TEXT: usize = 16_384;
const MAX_EMBED_LINE: usize = 4096;
const MAX_URL: usize = 2048;

/// What a mention in forwarded text names.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mention {
    User,
    Role,
    Channel,
}

/// A forwarded copy, read from a message's text.
#[derive(Debug, PartialEq, Eq)]
pub struct Forwarded<'a> {
    pub author: String,
    /// When the original was written, in milliseconds.
    pub timestamp_ms: Option<u64>,
    pub content: &'a str,
    /// What the forwarding sender wrote above the copy.
    pub note: Option<&'a str>,
}

/// JavaScript's `\s`.
fn is_space(character: char) -> bool {
    character.is_whitespace() || character == '\u{feff}'
}

fn trim(text: &str) -> &str {
    text.trim_matches(is_space)
}

/// One line of at most 96 UTF-16 units: control characters become spaces
/// and runs of spaces one. Empty if nothing is left.
fn compact(value: &str) -> String {
    let mut label = String::new();
    let mut gap = false;
    for character in value.chars() {
        let character = if character < ' ' || character == '\u{7f}' { ' ' } else { character };
        if is_space(character) {
            gap = !label.is_empty();
            continue;
        }
        if std::mem::take(&mut gap) {
            label.push(' ');
        }
        label.push(character);
    }
    let mut units = 0;
    let end = label
        .char_indices()
        .find(|(_, character)| {
            units += character.len_utf16();
            units > MAX_LABEL
        })
        .map_or(label.len(), |(at, _)| at);
    label.truncate(end);
    trim(&label).to_owned()
}

fn label(value: Option<String>, fallback: String) -> String {
    Some(compact(&value.unwrap_or_default())).filter(|label| !label.is_empty()).unwrap_or(fallback)
}

const MARKDOWN: &[char] = &['\\', '`', '*', '_', '~', '|', '[', ']'];

fn escape(value: &str) -> String {
    let mut escaped = String::with_capacity(value.len());
    for character in value.chars() {
        if MARKDOWN.contains(&character) {
            escaped.push('\\');
        }
        escaped.push(character);
    }
    escaped
}

fn unescape(value: &str) -> String {
    let mut plain = String::with_capacity(value.len());
    let mut characters = value.chars().peekable();
    while let Some(character) = characters.next() {
        match characters.peek() {
            Some(next) if character == '\\' && MARKDOWN.contains(next) => plain.push(characters.next().unwrap_or(character)),
            _ => plain.push(character),
        }
    }
    plain
}

/// Replaces each `<open ID>` of `text`, an ID being 17 to 20 digits, with
/// what `replace` makes of the ID.
fn replace_tags(text: &str, open: &str, optional: Option<char>, replace: &dyn Fn(&str) -> String) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find(open) {
        let after = &rest[at + open.len()..];
        let digits_from = usize::from(optional.is_some_and(|skip| after.starts_with(skip)));
        let digits = after[digits_from..].bytes().take_while(u8::is_ascii_digit).count();
        let end = digits_from + digits;
        if (17..=20).contains(&digits) && after[end..].starts_with('>') {
            out.push_str(&rest[..at]);
            out.push_str(&replace(&after[digits_from..end]));
            rest = &after[end + 1..];
        } else {
            out.push_str(&rest[..at + open.len()]);
            rest = after;
        }
    }
    out.push_str(rest);
    out
}

/// Makes the mentions of forwarded text plain names, so a copy pings
/// nobody: `resolve` gives the name of a user, role or channel ID.
pub fn sanitize_mentions(content: &str, resolve: &dyn Fn(Mention, &str) -> Option<String>) -> String {
    let last = |id: &str| id[id.len() - 4..].to_owned();
    let text = replace_tags(content, "<@", Some('!'), &|id| {
        format!("@\u{200b}{}", label(resolve(Mention::User, id), format!("user-{}", last(id))))
    });
    let text = replace_tags(&text, "<@&", None, &|id| {
        format!("@\u{200b}{}", label(resolve(Mention::Role, id), format!("role-{}", last(id))))
    });
    let text = replace_tags(&text, "<#", None, &|id| {
        format!("#{}", label(resolve(Mention::Channel, id), format!("channel-{}", last(id))))
    });
    let mut out = String::with_capacity(text.len());
    let mut rest = text.as_str();
    while let Some(at) = rest.find('@') {
        let after = &rest[at + 1..];
        let word = ["everyone", "here"].into_iter().find(|word| {
            after.get(..word.len()).is_some_and(|start| start.eq_ignore_ascii_case(word))
                && !after[word.len()..].starts_with(|next: char| next.is_ascii_alphanumeric() || next == '_')
        });
        out.push_str(&rest[..=at]);
        if word.is_some() {
            out.push('\u{200b}');
        }
        rest = after;
    }
    out.push_str(rest);
    out
}

/// A web link an embed may contribute: `http` or `https`, with a host and
/// no credentials.
fn web_url(value: &Value) -> Option<&str> {
    let url = value.as_str().filter(|url| (1..=MAX_URL).contains(&url.len()))?;
    let rest = url.strip_prefix("https://").or_else(|| url.strip_prefix("http://"))?;
    let host = rest.split(['/', '?', '#']).next()?;
    (!host.is_empty() && !host.contains('@') && !url.chars().any(|character| is_space(character) || character.is_control()))
        .then_some(url)
}

fn embed_line(value: &Value) -> Option<String> {
    let text = trim(value.as_str()?);
    (!text.is_empty()).then(|| {
        let mut units = 0;
        text.chars()
            .take_while(|character| {
                units += character.len_utf16();
                units <= MAX_EMBED_LINE
            })
            .collect()
    })
}

/// What a message's embeds add to a forwarded copy of it: the links of
/// each, or the text of one without links. `embeds` is the array of
/// Discord's message object.
pub fn embed_text(embeds: &[Value]) -> String {
    let mut fragments: Vec<String> = Vec::new();
    let mut add = |fragment: String| {
        if !fragments.contains(&fragment) {
            fragments.push(fragment);
        }
    };
    for embed in embeds {
        let urls: Vec<&str> = [
            &embed["url"],
            &embed["video"]["url"],
            &embed["image"]["url"],
            &embed["thumbnail"]["url"],
            &embed["author"]["url"],
            &embed["provider"]["url"],
        ]
        .into_iter()
        .filter_map(web_url)
        .collect();
        if !urls.is_empty() {
            urls.into_iter().for_each(|url| add(url.to_owned()));
            continue;
        }
        let fields = embed["fields"].as_array().map(Vec::as_slice).unwrap_or_default();
        let lines: Vec<String> = [&embed["author"]["name"], &embed["title"], &embed["description"]]
            .into_iter()
            .chain(fields.iter().flat_map(|field| [&field["name"], &field["value"]]))
            .chain([&embed["provider"]["name"]])
            .filter_map(embed_line)
            .collect();
        if !lines.is_empty() {
            add(lines.join("\n"));
        }
    }
    let text = fragments.join("\n");
    let mut units = 0;
    text.chars()
        .take_while(|character| {
            units += character.len_utf16();
            units <= MAX_EMBED_TEXT
        })
        .collect()
}

/// The text of a forwarded copy: the header, the original's text with its
/// mentions made plain, then what its embeds add that the text lacks.
pub fn compose(
    author: &str,
    timestamp_ms: Option<u64>,
    content: &str,
    embeds: &[Value],
    resolve: &dyn Fn(Mention, &str) -> Option<String>,
) -> String {
    let author = escape(&label(Some(author.to_owned()), "Unknown sender".to_owned()));
    let mut header = format!("{PREFIX}{author}**");
    if let Some(seconds) = timestamp_ms.map(|ms| ms / 1000).filter(|seconds| *seconds > 0) {
        header.push_str(&format!(" \u{2022} <t:{seconds}:f>"));
    }
    let body = trim(&sanitize_mentions(content, resolve)).to_owned();
    let embedded = embed_text(embeds);
    let added: Vec<&str> = embedded.split('\n').filter(|line| !line.is_empty() && !body.contains(line)).collect();
    let added = added.join("\n");
    let parts: Vec<&str> = [header.as_str(), body.as_str(), added.as_str()].into_iter().filter(|part| !part.is_empty()).collect();
    sanitize_mentions(&parts.join("\n\n"), &|_, _| None)
}

/// Reads a forwarded copy from a message's text, if it is one.
pub fn parse(text: &str) -> Option<Forwarded<'_>> {
    let start = if text.starts_with(PREFIX) { 0 } else { text.find(&format!("\n\n{PREFIX}"))? + 2 };
    let line_end = text[start..].find('\n').map(|at| start + at);
    let header = &text[start..line_end.unwrap_or(text.len())];
    if header.encode_utf16().count() > MAX_HEADER || header.contains(['\r', '\u{2028}', '\u{2029}']) {
        return None;
    }
    let named = &header[PREFIX.len()..];
    let (escaped, seconds) = match named.strip_suffix("**") {
        Some(escaped) => (escaped, None),
        None => {
            let (escaped, stamp) = named.rsplit_once("** \u{2022} <t:")?;
            let digits = stamp.strip_suffix(":f>")?;
            let valid = (1..=13).contains(&digits.len())
                && digits.bytes().all(|digit| digit.is_ascii_digit())
                && !digits.starts_with('0');
            (escaped, Some(digits.parse::<u64>().ok().filter(|_| valid)?))
        }
    };
    let author = unescape(escaped);
    if escaped.is_empty() || compact(&author) != author || escape(&author) != escaped {
        return None;
    }
    // The furthest moment JavaScript's `Date` holds.
    let timestamp_ms = match seconds {
        Some(seconds) => Some(seconds.checked_mul(1000).filter(|ms| *ms <= 8_640_000_000_000_000)?),
        None => None,
    };
    if line_end.is_some_and(|end| !text[end..].starts_with("\n\n")) {
        return None;
    }
    let note = (start > 0).then(|| &text[..start - 2]);
    if note.is_some_and(|note| trim(note).is_empty()) {
        return None;
    }
    Some(Forwarded {
        author,
        timestamp_ms,
        content: line_end.map_or("", |end| &text[end + 2..]),
        note,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn names(kind: Mention, id: &str) -> Option<String> {
        match (kind, id) {
            (Mention::User, "111111111111111111") => Some("Ada  Lovelace".to_owned()),
            (Mention::Channel, "333333333333333333") => Some("general".to_owned()),
            _ => None,
        }
    }

    #[test]
    fn a_copy_is_composed_as_the_old_client_composes_it() {
        // Each expected text is what the Electron client's
        // `composeSecureForwardText` returns for the same input.
        assert_eq!(
            compose("Bob [dev]_*", Some(1_700_000_000_999), " hi <@111111111111111111> and <@!222222222222222222> ", &[], &names),
            "**Forwarded copy from Bob \\[dev\\]\\_\\***\u{0020}\u{2022} <t:1700000000:f>\n\nhi @\u{200b}Ada Lovelace and @\u{200b}user-2222"
        );
        assert_eq!(
            compose("", None, "<@&444444444444444444> see <#333333333333333333> @everyone @HERE @hereafter", &[], &names),
            "**Forwarded copy from Unknown sender**\n\n@\u{200b}role-4444 see #general @\u{200b}everyone @\u{200b}HERE @hereafter"
        );
        let embeds = [
            json!({"url": "https://example.com/a", "thumbnail": {"url": "https://example.com/t.png"}, "title": "skipped"}),
            json!({"title": " Title ", "description": "Body", "fields": [{"name": "n", "value": "v"}], "provider": {"name": "P"}}),
            json!({"url": "https://user:pw@example.com/", "title": "Only text"}),
        ];
        assert_eq!(
            compose("Bob", Some(0), "see https://example.com/a", &embeds, &names),
            "**Forwarded copy from Bob**\n\nsee https://example.com/a\n\nhttps://example.com/t.png\nTitle\nBody\nn\nv\nP\nOnly text"
        );
        assert_eq!(compose("Bob", None, "", &[], &names), "**Forwarded copy from Bob**");
    }

    #[test]
    fn a_composed_copy_reads_back() {
        let text = compose("Bob [dev]", Some(1_700_000_000_000), "first\n\nsecond", &[], &names);
        assert_eq!(
            parse(&text),
            Some(Forwarded { author: "Bob [dev]".to_owned(), timestamp_ms: Some(1_700_000_000_000), content: "first\n\nsecond", note: None })
        );
        let noted = format!("look at this\n\n{text}");
        let read = parse(&noted).unwrap();
        assert_eq!((read.note, read.content), (Some("look at this"), "first\n\nsecond"));
        assert_eq!(parse("**Forwarded copy from Bob**").map(|read| read.content.to_owned()), Some(String::new()));
    }

    #[test]
    fn text_that_is_not_a_copy_is_not_read_as_one() {
        for text in [
            "hello",
            "**Forwarded copy from **",
            "**Forwarded copy from Bob**\nno blank line",
            "**Forwarded copy from Bob [dev]**\n\nunescaped name",
            "**Forwarded copy from Bob** \u{2022} <t:0123:f>\n\nleading zero",
            "**Forwarded copy from Bob** \u{2022} <t:9999999999999:f>\n\nno such date",
            "  \n\n**Forwarded copy from Bob**\n\nblank note",
            "**Forwarded copy from Bob  Two**\n\ntwo spaces",
        ] {
            assert_eq!(parse(text), None, "{text:?}");
        }
    }
}
