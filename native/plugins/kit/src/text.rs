//! A message's text as Discord reads it: how long it is, what in it must
//! stay as it is written to keep working, and the text backwards.

/// The longest message Discord takes, in UTF-16 units, without Nitro.
pub const LIMIT: usize = 2000;
/// And with it.
pub const NITRO_LIMIT: usize = 4000;

/// The UTF-16 units Discord counts `text` as.
pub fn units(text: &str) -> usize {
    text.encode_utf16().count()
}

/// Whether Discord takes `after` wherever it takes `before`: a message that
/// grows past the limit is refused, so what only decorates one is left out
/// then. The account's own limit is not known, so growing past 2000 counts
/// with Nitro too.
pub fn still_fits(before: &str, after: &str) -> bool {
    if after.len() <= LIMIT {
        return true;
    }
    let (before, after) = (units(before), units(after));
    [LIMIT, NITRO_LIMIT].into_iter().all(|limit| before > limit || after <= limit)
}

/// `text` split into what is a link or Discord's `<...>` markup (a mention,
/// an emoji, a timestamp) and what is not, in order: `(is_fixed, part)`.
/// Plugins that change wording leave the first kind alone, or it stops
/// working.
pub fn fixed_parts(text: &str) -> Vec<(bool, &str)> {
    let mut parts = Vec::new();
    let mut plain = 0;
    let mut at = 0;
    while let Some(found) = text[at..].find(['<', 'h', 'H']) {
        at += found;
        let length = fixed_at(&text[at..]);
        if length == 0 {
            at += 1;
            continue;
        }
        if plain < at {
            parts.push((false, &text[plain..at]));
        }
        parts.push((true, &text[at..at + length]));
        at += length;
        plain = at;
    }
    if plain < text.len() {
        parts.push((false, &text[plain..]));
    }
    parts
}

/// How much of the start of `text` is markup or a link, 0 for neither.
fn fixed_at(text: &str) -> usize {
    let starts = |with: &str| text.get(..with.len()).is_some_and(|start| start.eq_ignore_ascii_case(with));
    if let Some(inside) = text.strip_prefix('<') {
        let marks = ["@", "#", ":", "/", "a:", "t:", "id:", "http://", "https://"];
        return match inside.find(['>', '<', '\n']) {
            // Only a command's name has spaces in it, before its options.
            Some(end)
                if inside[end..].starts_with('>')
                    && marks.iter().any(|mark| inside.starts_with(mark))
                    && (inside.starts_with('/') || !inside[..end].contains(char::is_whitespace)) =>
            {
                end + 2
            }
            _ => 0,
        };
    }
    let scheme = match () {
        () if starts("https://") => 8,
        () if starts("http://") => 7,
        () => return 0,
    };
    let link = &text[..text.find(|letter: char| letter.is_whitespace() || matches!(letter, '<' | '>')).unwrap_or(text.len())];
    // Marks after a link belong to the sentence it is in, but a bracket may
    // close one of its own.
    let mut link = link.trim_end_matches(['.', ',', ':', ';', '!', '?', '\'', '"', '*', '_', '|']);
    while let Some(shorter) = link.strip_suffix(')')
        && link.matches(')').count() > link.matches('(').count()
    {
        link = shorter.trim_end_matches(['.', ',', ':', ';', '!', '?']);
    }
    if link.len() > scheme { link.len() } else { 0 }
}

/// Whether `letter` is part of the character before it: an accent, a skin
/// tone or what else makes one emoji of several.
fn joins(letter: char) -> bool {
    matches!(letter,
        '\u{300}'..='\u{36f}' | '\u{483}'..='\u{489}' | '\u{591}'..='\u{5bd}' | '\u{610}'..='\u{61a}' | '\u{64b}'..='\u{65f}'
        | '\u{900}'..='\u{903}' | '\u{93a}'..='\u{93c}' | '\u{93e}'..='\u{94f}' | '\u{e31}' | '\u{e34}'..='\u{e3a}'
        | '\u{e47}'..='\u{e4e}' | '\u{1ab0}'..='\u{1aff}' | '\u{1dc0}'..='\u{1dff}' | '\u{200d}' | '\u{20d0}'..='\u{20ff}'
        | '\u{3099}' | '\u{309a}' | '\u{fe00}'..='\u{fe0f}' | '\u{fe20}'..='\u{fe2f}' | '\u{1f3fb}'..='\u{1f3ff}'
        | '\u{e0020}'..='\u{e007f}')
}

/// `text` backwards, character by character. An emoji or an accented letter
/// made of several characters stays whole, and so do links, mentions and
/// server emojis.
pub fn reversed(text: &str) -> String {
    let flag = |letter: char| matches!(letter, '\u{1f1e6}'..='\u{1f1ff}');
    let mut out = String::with_capacity(text.len());
    for (fixed, part) in fixed_parts(text).into_iter().rev() {
        if fixed {
            out.push_str(part);
            continue;
        }
        let mut starts = Vec::new();
        let (mut last, mut flags) = ('\0', 0);
        for (at, letter) in part.char_indices() {
            // Two letters of the kind flags are made of are one flag.
            flags = if flag(letter) { flags + 1 } else { 0 };
            if at == 0 || !(joins(letter) || last == '\u{200d}' || (flags > 0 && flags % 2 == 0)) {
                starts.push(at);
            }
            last = letter;
        }
        let mut end = part.len();
        for start in starts.into_iter().rev() {
            out.push_str(&part[start..end]);
            end = start;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_message_may_not_grow_past_the_limit() {
        let near = "a".repeat(1990);
        assert!(still_fits("hi", "hi there"));
        assert!(still_fits(&near, &format!("{near} me")));
        assert!(!still_fits(&near, &format!("{near} and my signature")));
        // One that long already is the account's, or another plugin's, to send.
        let long = "a".repeat(2500);
        assert!(still_fits(&long, &format!("{long} and my signature")));
        assert!(!still_fits(&"a".repeat(3999), &"a".repeat(4001)));
        assert!(still_fits(&"a".repeat(5000), &"a".repeat(5001)));
        // Units, not bytes.
        assert!(still_fits(&"é".repeat(1999), &"é".repeat(2000)));
    }

    #[test]
    fn links_and_markup_are_told_from_words() {
        let fixed = |text: &str| -> Vec<String> {
            fixed_parts(text).into_iter().filter(|(fixed, _)| *fixed).map(|(_, part)| part.to_owned()).collect()
        };
        assert_eq!(fixed("see https://a.b/c, or (http://x.y/z_(w)). ok"), ["https://a.b/c", "http://x.y/z_(w)"]);
        assert_eq!(fixed("hi <@1> <@&2> <#3> <a:x:4> <:y:5> <t:6:R> </go:7>"), ["<@1>", "<@&2>", "<#3>", "<a:x:4>", "<:y:5>", "<t:6:R>", "</go:7>"]);
        assert_eq!(fixed("<https://a.b/c> 1 < 2 > 1, https:// <3 <hello> <: :> </go on:1>"), ["<https://a.b/c>", "</go on:1>"]);
        for text in ["", "héllo <@1", "a https://é.b/ü <:x:1>b", "HTTPS://A.B"] {
            assert_eq!(fixed_parts(text).into_iter().map(|(_, part)| part).collect::<String>(), text);
        }
    }

    #[test]
    fn text_goes_backwards_and_what_is_one_stays_whole() {
        assert_eq!(reversed("hello there"), "ereht olleh");
        assert_eq!(reversed("café ✨"), "✨ éfac");
        assert_eq!(reversed("cafe\u{301} 👍🏽 👩\u{200d}🚀!"), "!👩\u{200d}🚀 👍🏽 e\u{301}fac");
        assert_eq!(reversed("🇬🇧🇫🇷 a"), "a 🇫🇷🇬🇧");
        assert_eq!(reversed("hi <@12> see https://a.b/c."), ".https://a.b/c ees <@12> ih");
        assert_eq!(reversed(""), "");
    }
}
