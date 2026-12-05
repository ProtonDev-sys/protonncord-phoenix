//! MoreCommands: Vencord's and Equicord's plugin of the same name for
//! Phoenix, the commands that work on text. Each one is a slash command in
//! Phoenix's list; most send what they make of your text as you, and
//! `/wordcount` shows its count to you alone.

use protoncord_phoenix_api::{
    Command, CommandOption, CommandReply, Host, Invocation, Plugin, Status, export_plugin,
    options::{Options, Row},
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

fn reversed(text: &str) -> String {
    text.chars().rev().collect()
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

fn run(invocation: &Invocation) -> CommandReply {
    let message = invocation.text("message");
    let text = message.unwrap_or_default();
    match invocation.name.as_str() {
        "lenny" => CommandReply::Send(with_face(message, "( ͡° ͜ʖ ͡°)")),
        "disapprove" => CommandReply::Send(with_face(message, "ಠ_ಠ")),
        "mock" => CommandReply::Send(mocked(text)),
        "reverse" => CommandReply::Send(reversed(text)),
        "uppercase" => CommandReply::Send(text.to_uppercase()),
        "lowercase" => CommandReply::Send(text.to_lowercase()),
        "choose" => {
            let choices = choices(invocation.text("choices").unwrap_or_default());
            match choices.len() {
                0 => CommandReply::Notice("Give the choices, separated by commas.".into()),
                count => CommandReply::Send(choices[random_below(count)].to_owned()),
            }
        }
        "wordcount" => CommandReply::Notice(word_count(invocation.text("text").unwrap_or_default())),
        _ => CommandReply::Nothing,
    }
}

struct MoreCommands {
    host: Host,
    options: Options,
}

impl Plugin for MoreCommands {
    fn new(host: Host) -> Result<Self, Status> {
        Ok(Self { host, options: Options::load(host, &[])? })
    }

    fn start(&mut self) -> Result<(), Status> {
        // The page lists the commands, as the manifest does.
        self.options.publish(TITLE, DESCRIPTION)?;
        let mut rows = vec![Row::Section { title: "Commands".into(), subtitle: String::new() }];
        rows.extend(COMMANDS.iter().map(|command| Row::Text {
            title: format!("/{}", command.name),
            subtitle: command.description.to_owned(),
        }));
        self.options.set_extra(rows)?;
        self.host.commands()?.set(COMMANDS, run)
    }
}

export_plugin! {
    type: MoreCommands,
    id: "protonncord.more-commands",
    name: "MoreCommands",
    version: "0.1.0",
    capabilities: ["commands", "settings", "storage"]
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
