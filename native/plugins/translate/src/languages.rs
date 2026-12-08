//! The languages the menus offer, and the lists their dropdowns show.

/// Every language offered, by name: its code as the translators take it,
/// then what the dropdown calls it.
pub(crate) const LANGUAGES: &[(&str, &str)] = &[
    ("af", "Afrikaans"),
    ("sq", "Albanian"),
    ("am", "Amharic"),
    ("ar", "Arabic"),
    ("hy", "Armenian"),
    ("az", "Azerbaijani"),
    ("eu", "Basque"),
    ("be", "Belarusian"),
    ("bn", "Bengali"),
    ("bs", "Bosnian"),
    ("bg", "Bulgarian"),
    ("my", "Burmese"),
    ("ca", "Catalan"),
    ("ceb", "Cebuano"),
    ("zh-CN", "Chinese (Simplified)"),
    ("zh-TW", "Chinese (Traditional)"),
    ("co", "Corsican"),
    ("hr", "Croatian"),
    ("cs", "Czech"),
    ("da", "Danish"),
    ("nl", "Dutch"),
    ("en", "English"),
    ("eo", "Esperanto"),
    ("et", "Estonian"),
    ("tl", "Filipino"),
    ("fi", "Finnish"),
    ("fr", "French"),
    ("fy", "Frisian"),
    ("gl", "Galician"),
    ("ka", "Georgian"),
    ("de", "German"),
    ("el", "Greek"),
    ("gu", "Gujarati"),
    ("ht", "Haitian Creole"),
    ("ha", "Hausa"),
    ("haw", "Hawaiian"),
    ("he", "Hebrew"),
    ("hi", "Hindi"),
    ("hmn", "Hmong"),
    ("hu", "Hungarian"),
    ("is", "Icelandic"),
    ("ig", "Igbo"),
    ("id", "Indonesian"),
    ("ga", "Irish"),
    ("it", "Italian"),
    ("ja", "Japanese"),
    ("jv", "Javanese"),
    ("kn", "Kannada"),
    ("kk", "Kazakh"),
    ("km", "Khmer"),
    ("rw", "Kinyarwanda"),
    ("ko", "Korean"),
    ("ku", "Kurdish"),
    ("ky", "Kyrgyz"),
    ("lo", "Lao"),
    ("la", "Latin"),
    ("lv", "Latvian"),
    ("lt", "Lithuanian"),
    ("lb", "Luxembourgish"),
    ("mk", "Macedonian"),
    ("mg", "Malagasy"),
    ("ms", "Malay"),
    ("ml", "Malayalam"),
    ("mt", "Maltese"),
    ("mi", "Maori"),
    ("mr", "Marathi"),
    ("mn", "Mongolian"),
    ("ne", "Nepali"),
    ("no", "Norwegian"),
    ("ny", "Nyanja"),
    ("or", "Odia"),
    ("ps", "Pashto"),
    ("fa", "Persian"),
    ("pl", "Polish"),
    ("pt", "Portuguese"),
    ("pt-BR", "Portuguese (Brazil)"),
    ("pa", "Punjabi"),
    ("ro", "Romanian"),
    ("ru", "Russian"),
    ("sm", "Samoan"),
    ("gd", "Scottish Gaelic"),
    ("sr", "Serbian"),
    ("st", "Sesotho"),
    ("sn", "Shona"),
    ("sd", "Sindhi"),
    ("si", "Sinhala"),
    ("sk", "Slovak"),
    ("sl", "Slovenian"),
    ("so", "Somali"),
    ("es", "Spanish"),
    ("su", "Sundanese"),
    ("sw", "Swahili"),
    ("sv", "Swedish"),
    ("tg", "Tajik"),
    ("ta", "Tamil"),
    ("tt", "Tatar"),
    ("te", "Telugu"),
    ("th", "Thai"),
    ("tr", "Turkish"),
    ("tk", "Turkmen"),
    ("uk", "Ukrainian"),
    ("ur", "Urdu"),
    ("ug", "Uyghur"),
    ("uz", "Uzbek"),
    ("vi", "Vietnamese"),
    ("cy", "Welsh"),
    ("xh", "Xhosa"),
    ("yi", "Yiddish"),
    ("yo", "Yoruba"),
    ("zu", "Zulu"),
];

/// The code that has the translator work the language out.
pub(crate) const DETECT: &str = "auto";
const DETECT_LABEL: &str = "Detect language";

/// What a language is called: its name, "Detect language", or for a code
/// the list does not have (one written in the settings file), the code.
pub(crate) fn name(code: &str) -> &str {
    let code = code.trim();
    if code.eq_ignore_ascii_case(DETECT) {
        return DETECT_LABEL;
    }
    LANGUAGES.iter().find(|(known, _)| known.eq_ignore_ascii_case(code)).map_or(code, |(_, name)| name)
}

/// A dropdown of languages: what it lists and which is chosen.
pub(crate) struct Menu<'a> {
    pub(crate) labels: Vec<&'a str>,
    pub(crate) chosen: usize,
}

impl<'a> Menu<'a> {
    /// The languages, after "Detect language" where the translator may
    /// work the language out (`detect`), with `current` chosen. A code the
    /// list does not have is listed last, as itself: the dropdown shows
    /// what is set, whatever it is.
    pub(crate) fn new(detect: bool, current: &'a str) -> Self {
        let current = current.trim();
        let mut codes: Vec<&str> = detect.then_some(DETECT).into_iter().collect();
        codes.extend(LANGUAGES.iter().map(|(code, _)| *code));
        let found = codes.iter().position(|code| code.eq_ignore_ascii_case(current));
        let chosen = match found {
            Some(at) => at,
            None => {
                codes.push(current);
                codes.len() - 1
            }
        };
        let labels = codes.iter().map(|&code| name(code)).collect();
        Self { labels, chosen }
    }
}

/// The code of option `index` of a dropdown made with the same `detect`:
/// `None` for the option past the list, which is the code already set.
pub(crate) fn picked(detect: bool, index: usize) -> Option<&'static str> {
    match (detect, index) {
        (true, 0) => Some(DETECT),
        (true, index) => LANGUAGES.get(index - 1).map(|(code, _)| *code),
        (false, index) => LANGUAGES.get(index).map(|(code, _)| *code),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_list_is_in_the_order_of_its_names_with_each_code_once() {
        let names: Vec<&str> = LANGUAGES.iter().map(|(_, name)| *name).collect();
        let mut sorted = names.clone();
        sorted.sort_unstable();
        assert_eq!(names, sorted);
        let mut codes: Vec<String> = LANGUAGES.iter().map(|(code, _)| code.to_lowercase()).collect();
        codes.sort_unstable();
        codes.dedup();
        assert_eq!(codes.len(), LANGUAGES.len());
        // A choice is told to the plugin as a byte, and a page takes so many.
        assert!(LANGUAGES.len() + 2 <= protoncord_phoenix_api::MAX_CHOICES.min(255));
    }

    #[test]
    fn a_dropdown_chooses_what_is_set_and_tells_which_code_was_picked() {
        let to = Menu::new(false, " ZH-cn ");
        assert_eq!(to.labels[to.chosen], "Chinese (Simplified)");
        assert_eq!(to.labels.len(), LANGUAGES.len());
        assert_eq!(picked(false, to.chosen), Some("zh-CN"));

        let from = Menu::new(true, "auto");
        assert_eq!((from.chosen, from.labels[0]), (0, "Detect language"));
        assert_eq!(picked(true, 0), Some("auto"));
        assert_eq!(picked(true, 1), Some("af"));
        let spanish = from.labels.iter().position(|label| *label == "Spanish").unwrap();
        assert_eq!(picked(true, spanish), Some("es"));

        // A code from the settings file that the list does not have.
        let own = Menu::new(false, "tlh");
        assert_eq!(own.labels[own.chosen], "tlh");
        assert_eq!(own.chosen, LANGUAGES.len());
        assert_eq!(picked(false, own.chosen), None);
        assert_eq!(name("tlh"), "tlh");
        assert_eq!(name("JA"), "Japanese");
    }
}
