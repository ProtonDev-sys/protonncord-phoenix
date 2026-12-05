//! `protoncord.commands`: slash commands of the plugin's own, listed in
//! Phoenix's slash-command autocomplete beside its built-in ones and run in
//! the plugin when the user sends them.

use super::*;

pub const COMMANDS_INTERFACE_NAME: &str = "protoncord.commands";
pub const COMMANDS_INTERFACE_VERSION: u32 = 1;
/// An option of text.
pub const COMMAND_OPTION_STRING: u8 = 3;
/// An option holding a whole number.
pub const COMMAND_OPTION_INTEGER: u8 = 4;
/// A command's answer: do nothing more.
pub const COMMAND_NOTHING: u8 = 0;
/// A command's answer: send what it wrote, as the user, in the
/// conversation. Needs the `messages: send` permission.
pub const COMMAND_SEND: u8 = 1;
/// A command's answer: show what it wrote to the user alone, in a window
/// of the host's.
pub const COMMAND_NOTICE: u8 = 2;
/// The most commands one plugin may have.
pub const MAX_COMMANDS: usize = 25;
/// The most options one command may have.
pub const MAX_COMMAND_OPTIONS: usize = 25;
/// The longest text a command may answer.
pub const MAX_COMMAND_REPLY: usize = 4000;

#[repr(C)]
#[derive(Clone, Copy)]
pub struct CommandOptionV1 {
    pub struct_size: u32,
    /// `COMMAND_OPTION_STRING` or `COMMAND_OPTION_INTEGER`.
    pub kind: u8,
    /// 1 when the command needs it. Required options come first.
    pub required: u8,
    pub reserved: [u8; 2],
    /// 1 to 32 lowercase letters, digits, `-` and `_`.
    pub name: PcStr,
    /// 1 to 100 characters.
    pub description: PcStr,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct CommandV1 {
    pub struct_size: u32,
    pub reserved: u32,
    /// 1 to 32 lowercase letters, digits, `-` and `_`, without the `/`.
    pub name: PcStr,
    /// 1 to 100 characters.
    pub description: PcStr,
    pub options: *const CommandOptionV1,
    pub option_count: usize,
}

/// Runs one of the plugin's commands: `(user, channel, name, options,
/// reply)`. `options` is a JSON object of the options the user gave, by
/// name: text as strings, whole numbers as numbers. Returns
/// `COMMAND_NOTHING`, or `COMMAND_SEND` or `COMMAND_NOTICE` having written
/// the text to `reply`.
pub type CommandFn = unsafe extern "C" fn(*mut c_void, PcId, PcStr, PcStr, *const TextSinkV1) -> u8;
pub type CommandsSetFn =
    unsafe extern "C" fn(*mut c_void, *const CommandV1, usize, Option<CommandFn>, *mut c_void) -> Status;

#[repr(C)]
pub struct CommandsApiV1 {
    pub struct_size: u32,
    pub version: u32,
    pub context: *mut c_void,
    /// Replaces this plugin's commands (at most `MAX_COMMANDS`), all run by
    /// `run`; none removes them, as does unloading. `CONFLICT` when a
    /// built-in command or another plugin's has one of the names.
    pub set: CommandsSetFn,
}

impl Host {
    pub fn commands(self) -> Result<Commands, Status> {
        let table = self.lookup::<CommandsApiV1>(COMMANDS_INTERFACE_NAME, COMMANDS_INTERFACE_VERSION)?;
        // SAFETY: lookup grants access to the size/version prefix. The rest is size-checked.
        let valid = unsafe {
            (*table).struct_size as usize >= size_of::<CommandsApiV1>()
                && (*table).version >= COMMANDS_INTERFACE_VERSION
                && (&raw const (*table).set).cast::<Option<CommandsSetFn>>().read().is_some()
        };
        valid.then_some(Commands { table }).ok_or(INCOMPATIBLE_ABI)
    }
}

/// An option of a command.
#[derive(Clone, Copy, Debug)]
pub struct CommandOption<'a> {
    pub name: &'a str,
    pub description: &'a str,
    pub kind: u8,
    pub required: bool,
}

impl<'a> CommandOption<'a> {
    pub const fn text(name: &'a str, description: &'a str, required: bool) -> Self {
        Self { name, description, kind: COMMAND_OPTION_STRING, required }
    }

    pub const fn integer(name: &'a str, description: &'a str, required: bool) -> Self {
        Self { name, description, kind: COMMAND_OPTION_INTEGER, required }
    }
}

/// A command, without its `/`.
#[derive(Clone, Copy, Debug)]
pub struct Command<'a> {
    pub name: &'a str,
    pub description: &'a str,
    pub options: &'a [CommandOption<'a>],
}

/// What a command answers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CommandReply {
    Nothing,
    /// Send this as the user. Needs the `messages: send` permission.
    Send(String),
    /// Show this to the user alone.
    Notice(String),
}

/// A command the user sent.
#[derive(Clone, Debug, PartialEq)]
pub struct Invocation {
    /// The conversation it was sent in.
    pub channel: PcId,
    /// The command's name, without its `/`.
    pub name: String,
    /// The options the user gave, by name.
    pub options: Vec<(String, OptionValue)>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum OptionValue {
    Text(String),
    Integer(i64),
}

impl Invocation {
    /// The text option `name`, if the user gave it.
    pub fn text(&self, name: &str) -> Option<&str> {
        self.options.iter().find_map(|(option, value)| match value {
            OptionValue::Text(text) if option == name => Some(text.as_str()),
            _ => None,
        })
    }

    /// The whole-number option `name`, if the user gave it.
    pub fn integer(&self, name: &str) -> Option<i64> {
        self.options.iter().find_map(|(option, value)| match value {
            OptionValue::Integer(number) if option == name => Some(*number),
            _ => None,
        })
    }
}

type BoxedCommandHandler = Box<dyn Fn(&Invocation) -> CommandReply + Send + Sync>;

#[derive(Clone, Copy)]
pub struct Commands {
    table: *const CommandsApiV1,
}

// SAFETY: the host owns the immutable table for the plugin's lifetime.
unsafe impl Send for Commands {}
unsafe impl Sync for Commands {}

impl Commands {
    /// Replaces this plugin's commands, all run by `run`, which is given
    /// each one the user sends. Phoenix waits on it, so it must be quick.
    pub fn set(
        self,
        commands: &[Command<'_>],
        run: impl Fn(&Invocation) -> CommandReply + Send + Sync + 'static,
    ) -> Result<(), Status> {
        let options: Vec<Vec<CommandOptionV1>> = commands
            .iter()
            .map(|command| {
                command
                    .options
                    .iter()
                    .map(|option| CommandOptionV1 {
                        struct_size: size_of::<CommandOptionV1>() as u32,
                        kind: option.kind,
                        required: u8::from(option.required),
                        reserved: [0; 2],
                        name: PcStr::from_borrowed(option.name),
                        description: PcStr::from_borrowed(option.description),
                    })
                    .collect()
            })
            .collect();
        let records: Vec<CommandV1> = commands
            .iter()
            .zip(&options)
            .map(|(command, options)| CommandV1 {
                struct_size: size_of::<CommandV1>() as u32,
                reserved: 0,
                name: PcStr::from_borrowed(command.name),
                description: PcStr::from_borrowed(command.description),
                options: if options.is_empty() { ptr::null() } else { options.as_ptr() },
                option_count: options.len(),
            })
            .collect();
        // The handler lives until the plugin unloads; replacing it keeps the
        // old one, which the host may still be calling.
        let user: *mut BoxedCommandHandler = Box::into_raw(Box::new(Box::new(run)));
        let table = unsafe { &*self.table };
        // SAFETY: the records and what they borrow live for this call; the
        // trampoline matches `user`'s type, which lives as long as the plugin.
        status_result(unsafe {
            (table.set)(table.context, records.as_ptr(), records.len(), Some(command_trampoline), user.cast())
        })
    }

    /// Removes this plugin's commands.
    pub fn clear(self) -> Result<(), Status> {
        let table = unsafe { &*self.table };
        status_result(unsafe { (table.set)(table.context, ptr::null(), 0, None, ptr::null_mut()) })
    }
}

unsafe extern "C" fn command_trampoline(
    user: *mut c_void,
    channel: PcId,
    name: PcStr,
    options: PcStr,
    reply: *const TextSinkV1,
) -> u8 {
    catch_boundary(|| {
        // SAFETY: `user` is the handler `Commands::set` registered; the
        // texts and the sink are lent for this call.
        let run = unsafe { &*user.cast::<BoxedCommandHandler>() };
        let (Ok(name), Ok(options)) = (unsafe { name.as_str() }, unsafe { options.as_str() }) else {
            return COMMAND_NOTHING;
        };
        let invocation = Invocation { channel, name: name.to_owned(), options: parse_options(options) };
        let (answer, text) = match run(&invocation) {
            CommandReply::Nothing => return COMMAND_NOTHING,
            CommandReply::Send(text) => (COMMAND_SEND, text),
            CommandReply::Notice(text) => (COMMAND_NOTICE, text),
        };
        if reply.is_null() {
            return COMMAND_NOTHING;
        }
        // SAFETY: the host's sink lives for this call.
        unsafe { ((*reply).write)((*reply).context, PcStr::from_borrowed(&text)) };
        answer
    })
    .unwrap_or(COMMAND_NOTHING)
}

/// Reads the flat JSON object of options the host gives a command: names
/// to strings or whole numbers. Anything else is left out.
pub fn parse_options(json: &str) -> Vec<(String, OptionValue)> {
    let mut parser = Json { bytes: json.as_bytes(), at: 0 };
    parser.object().unwrap_or_default()
}

struct Json<'a> {
    bytes: &'a [u8],
    at: usize,
}

impl Json<'_> {
    fn space(&mut self) {
        while self.bytes.get(self.at).is_some_and(u8::is_ascii_whitespace) {
            self.at += 1;
        }
    }

    fn eat(&mut self, byte: u8) -> Option<()> {
        self.space();
        (self.bytes.get(self.at) == Some(&byte)).then(|| self.at += 1)
    }

    fn object(&mut self) -> Option<Vec<(String, OptionValue)>> {
        self.eat(b'{')?;
        let mut values = Vec::new();
        if self.eat(b'}').is_some() {
            return Some(values);
        }
        loop {
            self.space();
            let name = self.string()?;
            self.eat(b':')?;
            self.space();
            let value = match self.bytes.get(self.at)? {
                b'"' => OptionValue::Text(self.string()?),
                _ => OptionValue::Integer(self.integer()?),
            };
            values.push((name, value));
            if self.eat(b',').is_none() {
                self.eat(b'}')?;
                return Some(values);
            }
        }
    }

    fn integer(&mut self) -> Option<i64> {
        let start = self.at;
        if self.bytes.get(self.at) == Some(&b'-') {
            self.at += 1;
        }
        while self.bytes.get(self.at).is_some_and(u8::is_ascii_digit) {
            self.at += 1;
        }
        std::str::from_utf8(&self.bytes[start..self.at]).ok()?.parse().ok()
    }

    fn string(&mut self) -> Option<String> {
        if self.bytes.get(self.at) != Some(&b'"') {
            return None;
        }
        self.at += 1;
        let mut text = String::new();
        loop {
            let rest = std::str::from_utf8(&self.bytes[self.at..]).ok()?;
            let mut chars = rest.chars();
            let next = chars.next()?;
            self.at += next.len_utf8();
            match next {
                '"' => return Some(text),
                '\\' => {
                    let escape = *self.bytes.get(self.at)?;
                    self.at += 1;
                    text.push(match escape {
                        b'"' => '"',
                        b'\\' => '\\',
                        b'/' => '/',
                        b'b' => '\u{8}',
                        b'f' => '\u{c}',
                        b'n' => '\n',
                        b'r' => '\r',
                        b't' => '\t',
                        b'u' => {
                            let mut unit = self.hex()?;
                            if (0xd800..0xdc00).contains(&unit) {
                                // A surrogate pair: the low half follows.
                                if self.bytes.get(self.at..self.at + 2)? != b"\\u" {
                                    return None;
                                }
                                self.at += 2;
                                let low = self.hex()?;
                                unit = 0x10000 + ((unit - 0xd800) << 10) + (low.checked_sub(0xdc00)?);
                            }
                            char::from_u32(unit)?
                        }
                        _ => return None,
                    });
                }
                other => text.push(other),
            }
        }
    }

    fn hex(&mut self) -> Option<u32> {
        let digits = std::str::from_utf8(self.bytes.get(self.at..self.at + 4)?).ok()?;
        self.at += 4;
        u32::from_str_radix(digits, 16).ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn layout() {
        assert_eq!(size_of::<CommandOptionV1>(), 40);
        assert_eq!(std::mem::offset_of!(CommandOptionV1, name), 8);
        assert_eq!(std::mem::offset_of!(CommandOptionV1, description), 24);
        assert_eq!(size_of::<CommandV1>(), 56);
        assert_eq!(std::mem::offset_of!(CommandV1, name), 8);
        assert_eq!(std::mem::offset_of!(CommandV1, options), 40);
        assert_eq!(std::mem::offset_of!(CommandV1, option_count), 48);
        assert_eq!(size_of::<CommandsApiV1>(), 24);
        assert_eq!(std::mem::offset_of!(CommandsApiV1, set), 16);
    }

    #[test]
    fn reads_the_options_the_host_gives() {
        let options = parse_options(r#"{"text":"a \"quoted\" line\nnext é 😀","count":-12, "empty":""}"#);
        assert_eq!(
            options,
            vec![
                ("text".into(), OptionValue::Text("a \"quoted\" line\nnext é 😀".into())),
                ("count".into(), OptionValue::Integer(-12)),
                ("empty".into(), OptionValue::Text(String::new())),
            ]
        );
        assert!(parse_options("{}").is_empty());
        assert!(parse_options("not json").is_empty());
        let invocation = Invocation { channel: 0, name: "x".into(), options };
        assert_eq!(invocation.integer("count"), Some(-12));
        assert_eq!(invocation.text("count"), None);
        assert_eq!(invocation.text("empty"), Some(""));
    }
}
