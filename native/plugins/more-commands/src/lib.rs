//! MoreCommands: Vencord's and Equicord's plugin of the same name for
//! Phoenix, the commands that work on text. Each one is a slash command in
//! Phoenix's list; most send what they make of your text as you, and
//! `/wordcount` shows its count to you alone.

use protoncord_phoenix_api::{
    CONFLICT, Command, CommandOption, CommandReply, Host, Invocation, LogLevel, MAX_COMMAND_REPLY, Plugin, Status, export_plugin,
};
use std::{
    collections::hash_map::RandomState,
    hash::{BuildHasher, Hasher},
};

const TITLE: &str = "MoreCommands";
const DESCRIPTION: &str = "Adds slash commands that change or add to the text you send.";

const MESSAGE: CommandOption<'static> = CommandOption::text("message", "Your message", true);
const OPTIONAL_MESSAGE: CommandOption<'static> = CommandOption::text("message", "Your message", false);

const COMMANDS: &[Command<'static>] = &[
    Command { name: "lenny", description: "Adds ( ͡° ͜ʖ ͡°) to your message", options: &[OPTIONAL_MESSAGE] },
    Command { name: "disapprove", description: "Adds ಠ_ಠ to your message", options: &[OPTIONAL_MESSAGE] },
    Command { name: "mock", description: "Sends your message iN mOcK cAsE", options: &[MESSAGE] },
    Command { name: "reverse", description: "Sends your message backwards", options: &[MESSAGE] },
    Command { name: "uppercase", description: "Sends your message in capitals", options: &[MESSAGE] },
    Command { name: "lowercase", description: "Sends your message in small letters", options: &[MESSAGE] },
    Command {
        name: "choose",
        description: "Sends one of your choices, picked at random",
        options: &[CommandOption::text("choices", "The choices, separated by commas", true)],
    },
    Command {
        name: "wordcount",
        description: "Counts the words in your text, shown to you alone",
        options: &[CommandOption::text("text", "The text to count", true)],
    },
];

/// `message` and then `face`, or the face alone.
fn with_face(message: Option<&str>, face: &str) -> String {
    match message.map(str::trim).filter(|message| !message.is_empty()) {
        Some(message) => format!("{message} {face}"),
        None => face.to_owned(),
    }
}

/// Letters alternating small and capital, starting small. Anything that
/// is not a letter keeps its place in the alternation.
fn mocked(text: &str) -> String {
    let mut capital = false;
    let mut out = String::with_capacity(text.len());
    for character in text.chars() {
        if character.is_alphabetic() {
            if capital {
                out.extend(character.to_uppercase());
            } else {
                out.extend(character.to_lowercase());
            }
            capital = !capital;
        } else {
            out.push(character);
        }
    }
    out
}

/// The choices in a comma-separated list, without empty ones.
fn choices(list: &str) -> Vec<&str> {
    list.split(',').map(str::trim).filter(|choice| !choice.is_empty()).collect()
}

/// A number below `bound`, from the process's random hash keys.
fn random_below(bound: usize) -> usize {
    let mut hasher = RandomState::new().build_hasher();
    hasher.write_u64(std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |time| time.as_nanos() as u64));
    (hasher.finish() % bound.max(1) as u64) as usize
}

fn word_count(text: &str) -> String {
    let words = text.split_whitespace().count();
    let characters = text.chars().count();
    let plural = |count: usize, one: &str, many: &str| format!("{count} {}", if count == 1 { one } else { many });
    format!("{}, {}.", plural(words, "word", "words"), plural(characters, "character", "characters"))
}

/// `text` in words and what is between them, each word with whether it is a
/// link, a mention or a server emoji, which work only as they are written.
fn pieces(text: &str) -> impl DoubleEndedIterator<Item = (bool, &str)> {
    let mut pieces = Vec::new();
    let mut start = 0;
    let mut space = None;
    for (at, character) in text.char_indices() {
        if space.is_some_and(|space| space != character.is_whitespace()) {
            pieces.push(&text[start..at]);
            start = at;
        }
        space = Some(character.is_whitespace());
    }
    pieces.push(&text[start..]);
    pieces.into_iter().map(|piece| (piece.contains("://") || (piece.starts_with('<') && piece.ends_with('>')), piece))
}

fn worded(text: &str, change: impl Fn(&str) -> String) -> String {
    pieces(text).map(|(fixed, piece)| if fixed { piece.to_owned() } else { change(piece) }).collect()
}

/// `text` backwards. An emoji or a letter made of several characters stays
/// whole, or it falls apart.
fn reversed(text: &str) -> String {
    let joins = |character: char| {
        matches!(character, '\u{300}'..='\u{36f}' | '\u{200d}' | '\u{20e3}' | '\u{fe0e}' | '\u{fe0f}' | '\u{1f3fb}'..='\u{1f3ff}')
    };
    // Two letters of the kind flags are made of are one flag.
    let flag = |character: &char| matches!(character, '\u{1f1e6}'..='\u{1f1ff}');
    let mut out = String::with_capacity(text.len());
    for (fixed, piece) in pieces(text).rev() {
        let mut end = piece.len();
        for (at, character) in piece.char_indices().rev() {
            let before = &piece[..at];
            let whole = fixed
                || joins(character)
                || before.ends_with('\u{200d}')
                || (flag(&character) && before.chars().rev().take_while(flag).count() % 2 == 1);
            if at == 0 || !whole {
                out.push_str(&piece[at..end]);
                end = at;
            }
        }
    }
    out
}

/// Sends `text`, or says why there is nothing to send: what a command
/// answers with nothing in it, or too much, is dropped with the message.
fn send(text: String) -> CommandReply {
    if text.trim().is_empty() {
        CommandReply::Notice("There is no text to change.".into())
    } else if text.len() > MAX_COMMAND_REPLY {
        CommandReply::Notice("That is too long for a command to send.".into())
    } else {
        CommandReply::Send(text)
    }
}

fn run(invocation: &Invocation) -> CommandReply {
    let message = invocation.text("message");
    let text = message.unwrap_or_default();
    match invocation.name.as_str() {
        "lenny" => send(with_face(message, "( ͡° ͜ʖ ͡°)")),
        "disapprove" => send(with_face(message, "ಠ_ಠ")),
        "mock" => send(worded(text, mocked)),
        "reverse" => send(reversed(text)),
        "uppercase" => send(worded(text, str::to_uppercase)),
        "lowercase" => send(worded(text, str::to_lowercase)),
        "choose" => {
            let choices = choices(invocation.text("choices").unwrap_or_default());
            match choices.len() {
                0 => CommandReply::Notice("Give the choices, separated by commas.".into()),
                count => send(choices[random_below(count)].to_owned()),
            }
        }
        "wordcount" => CommandReply::Notice(word_count(invocation.text("text").unwrap_or_default())),
        _ => CommandReply::Nothing,
    }
}

struct MoreCommands {
    host: Host,
}

impl Plugin for MoreCommands {
    fn new(host: Host) -> Result<Self, Status> {
        Ok(Self { host })
    }

    fn start(&mut self) -> Result<(), Status> {
        self.host.settings()?.publish_page(TITLE, DESCRIPTION)?;
        let commands = self.host.commands()?;
        match commands.set(COMMANDS, run) {
            Err(CONFLICT) => {}
            done => return done,
        }
        // Discord or another plugin has one of the names. Which is not said,
        // so each is tried on its own, and the others are kept.
        let free: Vec<Command> =
            COMMANDS.iter().filter(|command| commands.set(&[**command], run) != Err(CONFLICT)).copied().collect();
        for command in COMMANDS.iter().filter(|command| free.iter().all(|free| free.name != command.name)) {
            self.host.log(LogLevel::INFO, &format!("/{} is left out: there is one already", command.name));
        }
        if free.is_empty() { Err(CONFLICT) } else { commands.set(&free, run) }
    }
}

export_plugin! {
    type: MoreCommands,
    id: "protonncord.more-commands",
    name: "MoreCommands",
    version: "0.1.0",
    capabilities: ["commands", "settings"]
}

#[cfg(test)]
mod tests {
    use super::*;
    use protoncord_phoenix_api::OptionValue;

    fn invoke(name: &str, options: &[(&str, &str)]) -> CommandReply {
        run(&Invocation {
            channel: 0,
            name: name.into(),
            options: options.iter().map(|(name, value)| ((*name).into(), OptionValue::Text((*value).into()))).collect(),
        })
    }

    #[test]
    fn faces_follow_the_message() {
        assert_eq!(invoke("lenny", &[]), CommandReply::Send("( ͡° ͜ʖ ͡°)".into()));
        assert_eq!(invoke("lenny", &[("message", " hi ")]), CommandReply::Send("hi ( ͡° ͜ʖ ͡°)".into()));
        assert_eq!(invoke("disapprove", &[("message", "no")]), CommandReply::Send("no ಠ_ಠ".into()));
    }

    #[test]
    fn text_is_changed() {
        assert_eq!(mocked("Hello, world"), "hElLo, WoRlD");
        assert_eq!(invoke("reverse", &[("message", "abc déf")]), CommandReply::Send("féd cba".into()));
        assert_eq!(invoke("uppercase", &[("message", "straße")]), CommandReply::Send("STRASSE".into()));
        assert_eq!(invoke("lowercase", &[("message", "ÀB")]), CommandReply::Send("àb".into()));
        assert_eq!(invoke("uppercase", &[("message", "hi <:Pog:1> https://a.b/c")]), CommandReply::Send("HI <:Pog:1> https://a.b/c".into()));
        assert_eq!(invoke("mock", &[("message", "hello <@1>")]), CommandReply::Send("hElLo <@1>".into()));
    }

    #[test]
    fn nothing_and_too_much_are_answered() {
        for name in ["mock", "reverse", "uppercase", "lowercase"] {
            assert!(matches!(invoke(name, &[("message", "  ")]), CommandReply::Notice(_)), "{name}");
            assert!(matches!(invoke(name, &[("message", &"я".repeat(2001))]), CommandReply::Notice(_)), "{name}");
        }
    }

    #[test]
    fn one_choice_is_sent() {
        for _ in 0..20 {
            let CommandReply::Send(pick) = invoke("choose", &[("choices", "tea, coffee,, water ")]) else { panic!() };
            assert!(["tea", "coffee", "water"].contains(&pick.as_str()), "{pick}");
        }
        assert!(matches!(invoke("choose", &[("choices", " , ")]), CommandReply::Notice(_)));
    }

    #[test]
    fn words_are_counted_for_the_user_alone() {
        assert_eq!(invoke("wordcount", &[("text", "one  two\tthree")]), CommandReply::Notice("3 words, 14 characters.".into()));
        assert_eq!(word_count("a"), "1 word, 1 character.");
        assert_eq!(invoke("nothing", &[]), CommandReply::Nothing);
    }

    #[test]
    fn the_commands_are_ones_phoenix_takes() {
        for command in COMMANDS {
            assert!(command.name.len() <= 32 && command.name.bytes().all(|byte| byte.is_ascii_lowercase()));
            assert!((1..=100).contains(&command.description.chars().count()), "{}", command.name);
        }
    }
}
