//! The user's MCP servers, as the tools on this PC list them, and the ones
//! a keyword that acts may use: none until the user switches one on.

use crate::backends::{Backend, GROK_NO_SERVERS, GROK_SERVER_TOOLS, Kept};
use serde_json::{Value, json};

/// The most servers the page lists for a backend.
pub const MOST: usize = 40;
/// The longest name kept: the page's rows take no more.
const LONGEST: usize = 60;

/// A backend's servers: those it listed last, and those switched on.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Servers {
    pub found: Vec<String>,
    pub chosen: Vec<String>,
}

impl Servers {
    pub fn read(text: &[u8]) -> Self {
        let value: Value = serde_json::from_slice(text).unwrap_or(Value::Null);
        let names = |key: &str| -> Vec<String> {
            value[key].as_array().into_iter().flatten().filter_map(Value::as_str).filter(|name| fits(name)).map(str::to_owned).collect()
        };
        Self { found: names("found"), chosen: names("chosen") }
    }

    pub fn write(&self) -> String {
        json!({"found": self.found, "chosen": self.chosen}).to_string()
    }
}

/// Switches `name` on or off among those `chosen`.
pub fn choose(chosen: &mut Vec<String>, name: &str, on: bool) {
    chosen.retain(|chosen| chosen != name);
    if on {
        chosen.push(name.to_owned());
    }
}

/// The arguments that list a backend's servers, for a backend that has any.
/// Codex's own plugins and apps bring servers too; a keyword that acts
/// runs without them, so they are not listed. The Grok CLI says what it
/// finds, its servers among the rest: its own, and Claude Code's and
/// Cursor's, which it takes as its own.
pub fn listing(backend: Backend) -> Option<&'static [&'static str]> {
    match backend {
        Backend::ClaudeCode => Some(&["mcp", "list"]),
        Backend::Codex => Some(&["--disable", "plugins", "--disable", "apps", "mcp", "list", "--json"]),
        Backend::GrokCli => Some(&["inspect", "--json"]),
        Backend::AntigravityCli => Some(&["mcp", "list"]),
        // Its own list of servers comes back empty from a server just
        // started; its settings have them.
        Backend::OpenCode => Some(crate::models::OPENCODE_SETTINGS),
        _ => None,
    }
}

/// The names of the servers in what `listing` printed. Codex's and the Grok
/// CLI's are those switched on in their own settings; Claude Code prints a
/// line for each, `name: command - status`, and the Antigravity CLI a table
/// of `NAME  TYPE  STATUS  COMMAND/URL`, the columns two spaces apart or more.
pub fn read_listed(backend: Backend, output: &[u8]) -> Vec<String> {
    let text = String::from_utf8_lossy(output);
    let named = |servers: &Value, on: &dyn Fn(&Value) -> bool| -> Vec<String> {
        let servers = servers.as_array().into_iter().flatten();
        servers.filter(|server| on(server)).filter_map(|server| server["name"].as_str().map(str::to_owned)).collect()
    };
    let names: Vec<String> = match backend {
        Backend::Codex => named(&serde_json::from_str(&text).unwrap_or(Value::Null), &|server| server["enabled"] != false),
        Backend::GrokCli => named(&serde_json::from_str::<Value>(&text).unwrap_or(Value::Null)["mcpServers"], &|server| {
            server["compatibilityStatus"] != "disabled" && server["enabled"] != false && server["disabled"] != true
        }),
        Backend::AntigravityCli => text
            .lines()
            .filter_map(|line| {
                let mut columns = line.trim().split("  ").map(str::trim).filter(|column| !column.is_empty());
                let (name, _, status) = (columns.next()?, columns.next()?, columns.next()?);
                (name != "NAME" && status == "enabled").then(|| name.to_owned())
            })
            .collect(),
        Backend::OpenCode => crate::models::opencode_documents(output)
            .iter()
            .filter_map(|document| document["mcp"]["servers"].as_object())
            .flat_map(|servers| servers.keys().cloned())
            .collect(),
        _ => text
            .lines()
            .filter(|line| line.contains(" - "))
            .filter_map(|line| Some(line.split_once(": ")?.0.trim().to_owned()))
            .collect(),
    };
    let mut kept: Vec<String> = Vec::new();
    for name in names {
        if fits(&name) && !kept.contains(&name) {
            kept.push(name);
        }
    }
    kept
}

/// Whether a name can be kept, shown and named on a command line.
fn fits(name: &str) -> bool {
    !name.is_empty() && name.chars().count() <= LONGEST && !name.chars().any(|character| character.is_control() || character == '"')
}

/// The name Claude Code gives a server's tools, after `mcp__`.
fn tool_prefix(name: &str) -> String {
    name.chars().map(|character| if character.is_ascii_alphanumeric() || matches!(character, '_' | '-') { character } else { '_' }).collect()
}

/// Whether a backend with none of its servers chosen is kept from them
/// without their names: there is nothing to list first.
pub fn needs_no_list(backend: Backend) -> bool {
    matches!(backend, Backend::ClaudeCode | Backend::GrokCli | Backend::AntigravityCli)
}

/// What keeps a run that acts to the servers chosen, given all those the
/// backend listed. Claude Code with none chosen runs with no settings of
/// the user's at all, and the Grok CLI with none of the tools that reach a
/// server, and the Antigravity CLI's agent with none of them. Otherwise each
/// of the others is kept out by its name, so a backend that could not be
/// told one of them is not run at all.
pub fn kept(backend: Backend, listed: &[String], chosen: &[String]) -> Result<Kept, String> {
    let others = listed.iter().filter(|name| !chosen.contains(name));
    let arguments = match backend {
        Backend::ClaudeCode if chosen.is_empty() => vec!["--restricted".into(), "--strict-mcp-config".into()],
        Backend::ClaudeCode => {
            let denied: Vec<String> = others.map(|name| format!("mcp__{}", tool_prefix(name))).collect();
            let mut arguments = vec!["--disable-slash-commands".to_owned()];
            if !denied.is_empty() {
                arguments.extend(["--disallowed-tools".to_owned(), denied.join(",")]);
            }
            arguments
        }
        Backend::Codex => {
            let mut arguments: Vec<String> = ["--disable", "plugins", "--disable", "apps"].iter().map(|&argument| argument.to_owned()).collect();
            for name in others {
                arguments.extend(["-c".to_owned(), format!("mcp_servers.\"{name}\".enabled=false")]);
            }
            arguments
        }
        Backend::GrokCli if chosen.is_empty() => {
            let arguments = vec!["--disallowed-tools".to_owned(), GROK_SERVER_TOOLS.to_owned()];
            return Ok(Kept { arguments, environment: GROK_NO_SERVERS.to_vec(), ..Kept::default() });
        }
        Backend::GrokCli => {
            // A rule that refuses every tool of a server, by its name as
            // the tools carry it.
            let mut arguments = Vec::new();
            for name in others {
                if tool_prefix(name) != *name {
                    return Err(format!("the Grok CLI cannot be kept from its MCP server {name:?}: switch every server off, or rename that one"));
                }
                arguments.extend(["--deny".to_owned(), format!("mcp__{name}")]);
            }
            arguments
        }
        Backend::AntigravityCli if chosen.is_empty() => Vec::new(),
        Backend::AntigravityCli => {
            // A rule that refuses every tool of a server, by its name.
            let mut denied = Vec::new();
            for name in others {
                if name.contains(['(', ')', '/', '*', ',']) {
                    return Err(format!(
                        "the Antigravity CLI cannot be kept from its MCP server {name:?}: switch every server off, or rename that one"
                    ));
                }
                denied.push(format!("mcp({name}/*)"));
            }
            let mut arguments = Vec::new();
            if !denied.is_empty() {
                arguments.extend(["--settings".to_owned(), json!({"permissions": {"deny": denied}}).to_string()]);
            }
            return Ok(Kept { arguments, servers: true, ..Kept::default() });
        }
        _ => Vec::new(),
    };
    Ok(Kept { arguments, ..Kept::default() })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn claude_codes_list_is_read() {
        let printed = "Checking MCP server health\u{2026}\n\nclaude.ai Claude Docs: https://api.example/mcp - \u{2714} Connected\n\
                       Roblox_Studio: cmd.exe /c cd /d x && .\\mcp.bat - \u{2714} Connected\n\
                       discord: C:\\x\\server.exe - \u{2717} Failed to connect\n";
        assert_eq!(read_listed(Backend::ClaudeCode, printed.as_bytes()), ["claude.ai Claude Docs", "Roblox_Studio", "discord"]);
        assert!(read_listed(Backend::ClaudeCode, b"No MCP servers configured.").is_empty());
    }

    #[test]
    fn codexs_list_is_read_without_those_switched_off() {
        let printed = br#"[{"name": "Roblox_Studio", "enabled": true}, {"name": "old", "enabled": false}, {"name": "discord", "enabled": true}]"#;
        assert_eq!(read_listed(Backend::Codex, printed), ["Roblox_Studio", "discord"]);
    }

    #[test]
    fn the_grok_clis_list_is_read_without_those_switched_off() {
        let printed = br#"{"grokVersion": "2.0.9", "mcpServers": [
            {"name": "Roblox_Studio", "transport": "stdio", "compatibilityStatus": "enabled", "vendor": "claude"},
            {"name": "old", "compatibilityStatus": "disabled"},
            {"name": "discord", "transport": "stdio"}], "mcpConfigProblems": []}"#;
        assert_eq!(read_listed(Backend::GrokCli, printed), ["Roblox_Studio", "discord"]);
        assert!(read_listed(Backend::GrokCli, b"{}").is_empty() && read_listed(Backend::GrokCli, b"not json").is_empty());
    }

    #[test]
    fn only_the_servers_chosen_are_left() {
        let listed = ["claude.ai Claude Docs".to_owned(), "Roblox_Studio".to_owned(), "discord".to_owned()];
        let arguments = |backend, listed: &[String], chosen: &[String]| kept(backend, listed, chosen).unwrap().arguments;
        assert_eq!(arguments(Backend::ClaudeCode, &listed, &[]), ["--restricted", "--strict-mcp-config"]);
        assert_eq!(
            arguments(Backend::ClaudeCode, &listed, &["discord".to_owned()]),
            ["--disable-slash-commands", "--disallowed-tools", "mcp__claude_ai_Claude_Docs,mcp__Roblox_Studio"]
        );
        assert_eq!(
            arguments(Backend::Codex, &listed[1..], &["discord".to_owned()]),
            ["--disable", "plugins", "--disable", "apps", "-c", "mcp_servers.\"Roblox_Studio\".enabled=false"]
        );
        assert!(kept(Backend::Codex, &listed, &[]).unwrap().environment.is_empty());
    }

    #[test]
    fn the_grok_cli_is_kept_to_the_servers_chosen() {
        let listed = ["Roblox_Studio".to_owned(), "discord".to_owned(), "notes-2".to_owned()];
        // None chosen: no tool that reaches a server, and none of them started.
        let none = kept(Backend::GrokCli, &[], &[]).unwrap();
        assert_eq!(none.arguments, ["--disallowed-tools", GROK_SERVER_TOOLS]);
        assert_eq!(none.environment, GROK_NO_SERVERS);
        let one = kept(Backend::GrokCli, &listed, &["discord".to_owned()]).unwrap();
        assert_eq!(one.arguments, ["--deny", "mcp__Roblox_Studio", "--deny", "mcp__notes-2"]);
        assert!(one.environment.is_empty(), "its servers are left on, and the others refused by name");
        // One it cannot be told to refuse is not let in by leaving it unsaid.
        let odd = ["discord".to_owned(), "my notes".to_owned()];
        assert!(kept(Backend::GrokCli, &odd, &["discord".to_owned()]).is_err());
        assert!(kept(Backend::GrokCli, &odd, &["my notes".to_owned(), "discord".to_owned()]).unwrap().arguments.is_empty());
        assert!(needs_no_list(Backend::GrokCli) && needs_no_list(Backend::ClaudeCode) && !needs_no_list(Backend::Codex));
    }

    #[test]
    fn the_antigravity_clis_list_is_read_and_it_is_kept_to_the_servers_chosen() {
        let printed = "NAME           TYPE   STATUS    COMMAND/URL\n\
                       Roblox_Studio  stdio  enabled   cmd.exe /c cd /d %LOCALAPPDATA%\\Roblox && .\\mcp.bat\n\
                       old notes      stdio  disabled  notes.exe\n\
                       my notes       http   enabled   https://notes.example/mcp\n";
        assert_eq!(read_listed(Backend::AntigravityCli, printed.as_bytes()), ["Roblox_Studio", "my notes"]);
        assert!(read_listed(Backend::AntigravityCli, b"No MCP servers configured.").is_empty());
        // None chosen: its agent inherits none of them.
        let none = kept(Backend::AntigravityCli, &[], &[]).unwrap();
        assert!(none.arguments.is_empty() && !none.servers);
        assert!(needs_no_list(Backend::AntigravityCli));
        let listed = ["Roblox_Studio".to_owned(), "my notes".to_owned(), "discord".to_owned()];
        let one = kept(Backend::AntigravityCli, &listed, &["discord".to_owned()]).unwrap();
        assert!(one.servers);
        assert_eq!(one.arguments, ["--settings", r#"{"permissions":{"deny":["mcp(Roblox_Studio/*)","mcp(my notes/*)"]}}"#]);
        let all = kept(Backend::AntigravityCli, &listed[..1], &["Roblox_Studio".to_owned()]).unwrap();
        assert!(all.servers && all.arguments.is_empty());
        // One a rule cannot name is not let in by leaving it unsaid.
        assert!(kept(Backend::AntigravityCli, &["a/b".to_owned(), "discord".to_owned()], &["discord".to_owned()]).is_err());
    }

    #[test]
    fn the_choice_is_kept() {
        let mut servers = Servers { found: vec!["a".into(), "b".into()], chosen: Vec::new() };
        choose(&mut servers.chosen, "b", true);
        choose(&mut servers.chosen, "b", true);
        assert_eq!(Servers::read(servers.write().as_bytes()), servers);
        choose(&mut servers.chosen, "b", false);
        assert!(servers.chosen.is_empty());
    }
}
