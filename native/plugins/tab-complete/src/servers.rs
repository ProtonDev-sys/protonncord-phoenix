//! Language servers the user added: found in Mason's registry and
//! installed here, or a program of their own. Each serves the blocks whose
//! fence names one of its words, before any built-in server; one for many
//! languages, as a spelling checker is, only where no other does.
//!
//! How a server is started, and which blocks it is for, come from
//! nvim-lspconfig (github.com/neovim/nvim-lspconfig), which keeps both for
//! every server the registry has; the user can change either.

use crate::{
    blocks::Language,
    install::{self, Anew},
    lsp::{Server, Spec},
    registry::{self, Install, Launch, Package, Plan},
};
use protoncord_phoenix_api::{DENIED, Host, NOT_FOUND, Run};
use serde_json::{Value, json};
use std::{io::Read, path::Path, time::Duration};

const REGISTRY_RELEASE: &str = "https://api.github.com/repos/mason-org/mason-registry/releases/latest";
/// Where the registry is kept in the plugin's folder.
const REGISTRY_KEPT: &str = "mason-registry.json";
/// How long the registry kept is used before it is fetched again.
pub const REGISTRY_FRESH: Duration = Duration::from_secs(24 * 60 * 60);
/// The most the registry holds, unpacked.
const REGISTRY_MOST: u64 = 64 << 20;

/// What an install ends with when the user did not allow it, which needs
/// no explaining to them.
pub const NOT_ALLOWED: &str = "not allowed";

fn folder_of(host: Host) -> Result<std::path::PathBuf, String> {
    host.data_dir().map_err(|_| "The plugin's folder could not be found".to_owned())
}

/// The registry's language servers: kept from today, or else fetched from
/// its latest release, or else kept from before when it cannot be.
pub fn registry(host: Host) -> Result<Vec<Package>, String> {
    let kept = folder_of(host)?.join(REGISTRY_KEPT);
    let fresh = std::fs::metadata(&kept)
        .and_then(|metadata| metadata.modified())
        .ok()
        .and_then(|modified| modified.elapsed().ok())
        .is_some_and(|age| age < REGISTRY_FRESH);
    let read_kept = || std::fs::read(&kept).ok().and_then(|bytes| registry::read(&bytes).ok());
    if fresh && let Some(packages) = read_kept() {
        return Ok(packages);
    }
    let fetched = (|| {
        let answer: Value = serde_json::from_slice(&install::get(host, REGISTRY_RELEASE)?).map_err(|_| "GitHub's answer was not JSON".to_owned())?;
        let url = answer["assets"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|asset| asset["name"] == "registry.json.zip")
            .and_then(|asset| asset["browser_download_url"].as_str())
            .ok_or("Its release has no list of servers")?;
        let archive = install::get(host, url)?;
        let mut bytes = Vec::new();
        install::unzip(&mut std::io::Cursor::new(archive), &mut |name, content| {
            if name == "registry.json" { content.take(REGISTRY_MOST).read_to_end(&mut bytes).map(|_| ()) } else { Ok(()) }
        })
        .map_err(|_| "The list of servers is damaged".to_owned())?;
        let packages = registry::read(&bytes)?;
        let _ = std::fs::write(&kept, &bytes);
        Ok::<_, String>(packages)
    })();
    fetched.or_else(|error| read_kept().ok_or(error))
}

/// One server the user added.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Added {
    /// Its name, which is also how it is known here.
    pub name: String,
    /// Its name in Mason's registry, for one installed from there.
    pub package: Option<String>,
    pub version: String,
    /// Where it was installed from, as npm.
    pub from: String,
    /// The languages it is for, as the registry names them.
    pub languages: Vec<String>,
    /// The program started, by its name under `run`.
    pub program: String,
    /// A file of the plugin's folder the program is given first, as
    /// `node` is given a server's script, by its path there.
    pub file: Option<String>,
    /// What comes before the file, as `-jar`.
    pub before: Vec<String>,
    /// What the server is started with, after those.
    pub arguments: Vec<String>,
    /// The words after a fence it serves.
    pub words: Vec<String>,
    /// Its arguments and words as they were before the user changed them.
    pub first_arguments: Vec<String>,
    pub first_words: Vec<String>,
    /// Its folder under the plugin's `programs`, for one installed here.
    pub home: Option<String>,
    /// What it was allowed while the plugin ran, given back when it goes.
    pub entries: Vec<String>,
    pub on: bool,
}

/// How each kind of block is named to a server: its language's ID and the
/// extension of a file of it, by the words that name it, the usual first.
const LANGUAGES: &[(&str, &str, &str)] = &[
    ("bash sh shell zsh ksh", "shellscript", "sh"),
    ("cs csharp c#", "csharp", "cs"),
    ("fs fsharp f#", "fsharp", "fs"),
    ("md markdown", "markdown", "md"),
    ("yaml yml", "yaml", "yaml"),
    ("py python", "python", "py"),
    ("js javascript", "javascript", "js"),
    ("jsx", "javascriptreact", "jsx"),
    ("ts typescript", "typescript", "ts"),
    ("tsx", "typescriptreact", "tsx"),
    ("rb ruby", "ruby", "rb"),
    ("rs rust", "rust", "rs"),
    ("go golang", "go", "go"),
    ("kt kotlin", "kotlin", "kt"),
    ("hs haskell", "haskell", "hs"),
    ("ex elixir", "elixir", "ex"),
    ("pl perl", "perl", "pl"),
    ("ps1 powershell pwsh", "powershell", "ps1"),
    ("tf terraform hcl", "terraform", "tf"),
    ("jl julia", "julia", "jl"),
    ("clj clojure", "clojure", "clj"),
    ("erl erlang", "erlang", "erl"),
    ("ml ocaml", "ocaml", "ml"),
    ("tex latex", "latex", "tex"),
    ("dockerfile docker", "dockerfile", "dockerfile"),
    ("cpp c++ cc cxx", "cpp", "cpp"),
    ("lua", "lua", "lua"),
    ("luau", "luau", "luau"),
];

/// The language ID and file extension of blocks named `word`.
pub fn language_of(word: &str) -> (String, String) {
    let word = word.to_lowercase();
    if let Some((_, id, extension)) = LANGUAGES.iter().find(|(words, _, _)| words.split(' ').any(|known| known == word)) {
        return ((*id).to_owned(), (*extension).to_owned());
    }
    match Language::named(&word) {
        Language::Other => (word.clone(), word),
        language => (language.lsp_id().to_owned(), language.extension().to_owned()),
    }
}

/// The words a server is for, from nvim-lspconfig's file types and the
/// registry's languages, with the names blocks of them often have. What
/// Neovim alone tells apart, as `yaml.gitlab`, is left out.
pub fn words_for(filetypes: &[String], languages: &[String]) -> Vec<String> {
    let named = languages.iter().map(|language| language.to_lowercase().replace(' ', ""));
    let mut out: Vec<&str> = Vec::new();
    let typed: Vec<String> = named.chain(filetypes.iter().filter(|filetype| !filetype.contains('.')).cloned()).collect();
    for word in &typed {
        let known = LANGUAGES.iter().find(|(words, id, _)| id == word || words.split(' ').any(|known| known == word));
        match known {
            Some((words, _, _)) => out.extend(words.split(' ')),
            None => out.push(word),
        }
    }
    crate::config::words(&out.join(" "))
}

/// The quoted strings of a Lua table that holds nothing else, as
/// `{ 'gopls', "serve" }`; `None` when it holds more, as a variable.
fn strings(table: &str) -> Option<Vec<String>> {
    let mut out = Vec::new();
    let mut rest = table.trim();
    while !rest.is_empty() {
        let quote = rest.chars().next()?;
        if quote != '\'' && quote != '"' {
            return None;
        }
        let end = rest[1..].find(quote)? + 1;
        out.push(rest[1..end].to_owned());
        rest = rest[end + 1..].trim_start().trim_start_matches(',').trim_start();
        // A comment to the end of its line.
        while rest.starts_with("--") {
            rest = rest.split_once('\n').map_or("", |(_, after)| after).trim_start();
        }
    }
    Some(out)
}

/// The table after `key = ` in an nvim-lspconfig file, if it is written out.
fn table<'a>(text: &'a str, key: &str) -> Option<&'a str> {
    let start = text.lines().find_map(|line| {
        let trimmed = line.trim_start();
        let after = trimmed.strip_prefix(key)?.trim_start().strip_prefix('=')?.trim_start();
        after.starts_with('{').then(|| text.find(line).map(|at| at + (line.len() - after.len())))?
    })?;
    let end = text[start..].find('}')? + start;
    Some(&text[start + 1..end])
}

/// The command a server is started with: its program, empty where it is
/// looked for first, and its arguments.
type Command = (String, Vec<String>);

/// The command where nvim-lspconfig looks for the program first:
/// `vim.lsp.rpc.start({ cmd, '--stdio' }, …)`.
fn looked_for(text: &str) -> Option<Command> {
    let after = text.split_once("rpc.start(")?.1.trim_start().strip_prefix('{')?;
    let table = after.split_once('}')?.0;
    let (program, arguments) = table.split_once(',').unwrap_or((table, ""));
    let program = strings(program).and_then(|program| program.into_iter().next()).unwrap_or_default();
    Some((program, strings(arguments)?))
}

/// What nvim-lspconfig says of a server: the command that starts it, and
/// the file types it is for.
pub fn lspconfig(text: &str) -> (Option<Command>, Vec<String>) {
    let command = table(text, "cmd").and_then(strings).filter(|command| !command.is_empty());
    let command = command.map(|command| (command[0].clone(), command[1..].to_vec()));
    let filetypes = table(text, "filetypes").and_then(strings).unwrap_or_default();
    (command.or_else(|| looked_for(text)), filetypes)
}

/// What the server `package`, installed by `plan`, is started with, when
/// nvim-lspconfig starts it with `command`: its arguments, if they are for
/// the same program (it starts some servers by another, as `scarb`), or
/// else what is known of it.
fn started_with(package: &str, plan: &Plan, command: Option<Command>) -> Vec<String> {
    let is_its_own = |program: &str| match &plan.launch {
        _ if program.is_empty() || program.eq_ignore_ascii_case(package) => true,
        Launch::Program(own) => program.eq_ignore_ascii_case(own),
        Launch::NpmBin { bin, .. } => program == bin,
        // Its script or archive, by a name of its own.
        Launch::Interpreted { .. } => part_of(program).is_none(),
    };
    let known = STARTED_WITH.iter().find(|(name, _)| *name == package).map(|(_, arguments)| *arguments);
    match (command.filter(|(program, _)| is_its_own(program)), known) {
        (Some((_, arguments)), _) => arguments,
        (None, Some(known)) => known.iter().map(|argument| (*argument).to_owned()).collect(),
        // As good as every server that Node.js runs is asked to talk so.
        (None, None) if matches!(plan.launch, Launch::NpmBin { .. } | Launch::Interpreted { program: "node", .. }) => vec!["--stdio".into()],
        (None, None) => Vec::new(),
    }
}

/// The text of a command line as its arguments: apart where there is
/// space, but for what is in double quotes.
pub fn split(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut word: Option<String> = None;
    let mut quoted = false;
    for character in text.chars() {
        match character {
            '"' => {
                quoted = !quoted;
                word.get_or_insert_default();
            }
            space if space.is_whitespace() && !quoted => out.extend(word.take()),
            other => word.get_or_insert_default().push(other),
        }
    }
    out.extend(word);
    out.truncate(64);
    out
}

/// `arguments` as [`split`] reads them.
pub fn joined(arguments: &[String]) -> String {
    let one = |argument: &String| {
        if argument.is_empty() || argument.contains(char::is_whitespace) { format!("\"{argument}\"") } else { argument.clone() }
    };
    arguments.iter().map(one).collect::<Vec<_>>().join(" ")
}

/// What has to be installed on the PC for `program` to be there, when it is
/// not a server itself.
pub fn part_of(program: &str) -> Option<&'static str> {
    Some(match program {
        "npm" | "node" => "Node.js",
        "python" => "Python",
        "cargo" => "Rust",
        "go" => "Go",
        "java" => "Java",
        "dotnet" => "the .NET SDK",
        "gem" | "ruby" => "Ruby",
        "php" => "PHP",
        _ => return None,
    })
}

/// Why `program` was not found, for the user.
pub fn missing(program: &str) -> String {
    match part_of(program) {
        Some(part) => format!("Needs {part}, which is not installed"),
        None => format!("{program} was not found on this PC"),
    }
}

/// Runs an installer, to its end: up to half an hour, as a build can take.
fn run_installer(host: Host, program: &str, arguments: &[&str]) -> Result<(), String> {
    let run = Run { timeout: Duration::from_secs(1800), max_output: 4 << 20, ..Run::new(program, arguments) };
    let ran = host.desktop().and_then(|desktop| desktop.run(&run)).map_err(|status| match status {
        NOT_FOUND => missing(program),
        status => format!("{program} could not be run (status {status})"),
    })?;
    if ran.exit_code == 0 {
        return Ok(());
    }
    let said = String::from_utf8_lossy(&ran.errors);
    if stands_in(&said) {
        return Err(missing(program));
    }
    Err(format!("{program}: {}", complaint(&said).unwrap_or_else(|| format!("it ended with code {}", ran.exit_code))))
}

/// Whether what said this only stands for a program that is not installed:
/// Windows' own `python`, or a `dotnet` that runs programs and has no SDK.
fn stands_in(said: &str) -> bool {
    said.contains("Microsoft Store") || said.contains("No .NET SDKs were found")
}

/// `text` without the codes that colour it in a terminal.
fn without_colours(text: &str) -> String {
    let mut parts = text.split("\u{1b}[");
    let mut out = parts.next().unwrap_or("").to_owned();
    for part in parts {
        // The code's numbers, and the letter that ends it.
        out.push_str(part.trim_start_matches(|c: char| c.is_ascii_digit() || c == ';').get(1..).unwrap_or(""));
    }
    out
}

/// The line of what a program said that tells what went wrong: the first
/// that names an error, or else the last.
fn complaint(said: &str) -> Option<String> {
    let said = &without_colours(said);
    let lines = || said.lines().map(str::trim).filter(|line| !line.is_empty());
    // npm ends with where its log is, and starts with codes.
    let telling = |line: &&str| {
        let lower = line.to_ascii_lowercase();
        let dull = ["npm error code", "npm error errno", "npm error syscall", "log of this run", ".log"];
        lower.contains("error") && !dull.iter().any(|dull| lower.contains(dull))
    };
    let line = lines().find(telling).or_else(|| lines().next_back())?;
    let line = ["npm error ", "error: ", "ERROR: "].iter().fold(line, |line, start| line.strip_prefix(start).unwrap_or(line));
    let short: String = line.chars().take(160).collect();
    Some(if short.len() < line.len() { format!("{}…", short.trim_end()) } else { short })
}

/// The script an npm package's command runs, by its path in `home`.
fn npm_bin(home: &Path, package: &str, bin: &str) -> Result<String, String> {
    let folder = home.join("node_modules").join(package);
    let manifest: Value = std::fs::read(folder.join("package.json"))
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .ok_or_else(|| format!("{package} was not installed"))?;
    let script = match &manifest["bin"] {
        Value::String(script) => script.clone(),
        Value::Object(bins) => bins.get(bin).and_then(Value::as_str).ok_or_else(|| format!("{package} has no command {bin}"))?.to_owned(),
        _ => return Err(format!("{package} has no command")),
    };
    let script = format!("node_modules/{package}/{}", script.trim_start_matches("./"));
    if !registry::within(&script) {
        return Err(format!("{package}'s command is outside its folder"));
    }
    Ok(script)
}

/// Asks the user to allow `entries`, unless they have already. Must be
/// called within a few seconds of their click, which is what lets it ask.
pub fn allow(host: Host, entries: &[String], reason: &str) -> Result<(), String> {
    let asked: Vec<&str> = entries.iter().map(String::as_str).collect();
    match host.desktop().and_then(|desktop| desktop.ask_permission(&asked, reason)) {
        Ok(()) => Ok(()),
        Err(DENIED) => Err(NOT_ALLOWED.into()),
        Err(status) => Err(format!("It could not be allowed (status {status})")),
    }
}

/// Why the user is asked, when `name` is to be installed.
pub fn to_install(name: &str) -> String {
    format!("To install {name} and use it in code blocks")
}

/// Whether `program` can be started: found where the host looks for it.
fn is_here(host: Host, program: &str, arguments: &[&str]) -> bool {
    match host.desktop().and_then(|desktop| desktop.start(&Run::new(program, arguments))) {
        Ok(process) => {
            process.end();
            true
        }
        Err(status) => status != NOT_FOUND,
    }
}

/// Whether the PC has a built-in server that the plugin did not install.
pub fn on_this_pc(host: Host, server: Server) -> bool {
    // It says nothing of its version, and waits to be talked to.
    if server == Server::Pyright {
        return host.desktop().and_then(|desktop| desktop.start(&Run::new(server.program(), &["--stdio"]))).map(|process| process.end()).is_ok();
    }
    // What stands for one that is not installed, as rustup's, ends badly.
    let run = Run { timeout: Duration::from_secs(20), ..Run::new(server.program(), &["--version"]) };
    host.desktop().and_then(|desktop| desktop.run(&run)).is_ok_and(|ran| ran.exit_code == 0)
}

/// Whether what `plan` needs on the PC is there, before anything is
/// downloaded for it.
fn ready_for(host: Host, plan: &Plan) -> Result<(), String> {
    let Launch::Interpreted { program, .. } = &plan.launch else { return Ok(()) };
    let version = [if *program == "java" { "-version" } else { "--version" }];
    let run = Run { timeout: Duration::from_secs(30), ..Run::new(program, &version) };
    match host.desktop().and_then(|desktop| desktop.run(&run)) {
        Ok(ran) if ran.exit_code == 0 => Ok(()),
        Ok(_) | Err(NOT_FOUND) => Err(missing(program)),
        // It is there; how it goes from here is for the server to say.
        Err(_) => Ok(()),
    }
}

/// Installs what `plan` says into its folder, in place of the copy there
/// was, which stays when this fails. The server must have been stopped.
/// What it is started by: the program, what comes before its file, and the
/// file, by its path in the plugin's folder.
fn fetch(host: Host, plan: &Plan, told: &dyn Fn(&str)) -> Result<(String, Vec<String>, Option<String>), String> {
    ready_for(host, plan)?;
    if let Some(installer) = plan.installer() {
        told(&format!("Installing with {installer}"));
    }
    // Go puts what it builds in the user's own folder for it, on PATH.
    if let Install::Golang { module } = &plan.install {
        run_installer(host, "go", &["install", module])?;
        if !is_here(host, &plan.home, &["version"]) {
            return Err("Go built it in a folder that is not on PATH".into());
        }
        return Ok((plan.home.clone(), Vec::new(), None));
    }
    let home = folder_of(host)?.join("programs").join(&plan.home);
    let anew = Anew::make(&home)?;
    let home_text = home.to_string_lossy().into_owned();
    match &plan.install {
        Install::Files { files, strip, program, .. } => {
            for (at, file) in files.iter().enumerate() {
                told("Downloading");
                let part = home.join(".download");
                install::download(host, &file.url, &part, &|so_far| told(&format!("Downloading, {} MB so far", so_far >> 20)))?;
                told("Unpacking");
                install::unpack(&home, &file.name, &part, if at == 0 { strip } else { "" })?;
                let _ = std::fs::remove_file(part);
            }
            // The program, named as the host runs it.
            if let (Some(found), Launch::Program(name)) = (program, &plan.launch) {
                let found = home.join(found);
                let extension = found.extension().and_then(|extension| extension.to_str()).unwrap_or("exe").to_ascii_lowercase();
                std::fs::rename(&found, found.with_file_name(format!("{name}.{extension}")))
                    .map_err(|_| "Its program is not where the list says".to_owned())?;
            }
        }
        Install::Npm { packages } => {
            let mut arguments = vec!["install", "--prefix", &home_text, "--no-audit", "--no-fund", "--omit=dev", "--loglevel=error"];
            arguments.extend(packages.iter().map(String::as_str));
            run_installer(host, "npm", &arguments)?;
        }
        Install::Pypi { package } => {
            run_installer(host, "python", &["-m", "venv", &home_text])?;
            let python = home.join("Scripts").join("python.exe").to_string_lossy().into_owned();
            run_installer(host, "python", &["-m", "pip", "--disable-pip-version-check", "--python", &python, "install", package])?;
        }
        Install::Cargo { name, version, git, features } => {
            told("Building with cargo, which can take minutes");
            let mut arguments = vec!["install", "--root", &home_text, "--locked"];
            match git {
                Some(git) => arguments.extend(["--git", git.as_str()]),
                None => arguments.extend(["--version", version.as_str()]),
            }
            if let Some(features) = features {
                arguments.extend(["--features", features.as_str()]);
            }
            arguments.push(name);
            run_installer(host, "cargo", &arguments)?;
        }
        Install::Nuget { package, version } => {
            run_installer(host, "dotnet", &["tool", "install", package, "--version", version, "--tool-path", &home_text])?;
        }
        Install::Gem { packages } => {
            let bin = home.join("bin").to_string_lossy().into_owned();
            let mut arguments = vec!["install", "--no-document", "--install-dir", &home_text, "--bindir", &bin];
            arguments.extend(packages.iter().map(String::as_str));
            run_installer(host, "gem", &arguments)?;
            // Gems are found where these say: here, not among the user's.
            let starter = format!(
                "@echo off\r\nsetlocal\r\nset \"GEM_HOME=%~dp0.\"\r\nset \"GEM_PATH=%~dp0.\"\r\ncall \"%~dp0bin\\{}.bat\" %*\r\n",
                plan.home
            );
            std::fs::write(home.join(format!("{}.cmd", plan.home)), starter).map_err(|error| format!("Its files could not be written: {error}"))?;
        }
        Install::Golang { .. } => {}
    }
    let at_home = |file: &str| format!("programs/{}/{file}", plan.home);
    let started = match &plan.launch {
        Launch::Program(program) => {
            let there = |file: String| ["", "bin", "Scripts"].iter().any(|inside| home.join(inside).join(&file).is_file());
            if !["exe", "cmd", "bat"].iter().any(|extension| there(format!("{program}.{extension}"))) {
                return Err(format!("It has no program called {program}"));
            }
            (program.clone(), Vec::new(), None)
        }
        Launch::Interpreted { program, before, file } => {
            if !home.join(file).is_file() {
                return Err("Its program is not where the list says".into());
            }
            ((*program).to_owned(), before.clone(), Some(at_home(file)))
        }
        Launch::NpmBin { package, bin } => ("node".into(), Vec::new(), Some(at_home(&npm_bin(&home, package, bin)?))),
    };
    anew.keep();
    Ok(started)
}

/// What a few servers are started with that nvim-lspconfig works out as it
/// goes.
const STARTED_WITH: [(&str, &[&str]); 2] =
    [("omnisharp", &["--languageserver", "--encoding", "utf-8", "-z"]), ("visualforce-language-server", &["--stdio"])];

/// Installs `package` from the registry, having asked the user to allow
/// what it runs. `told` hears how it goes. Must be called within a few
/// seconds of their click, and with the server stopped.
///
/// The words it serves are its own; the plugin's other names for the same
/// languages are the caller's to add.
pub fn install(host: Host, package: &Package, told: &dyn Fn(&str)) -> Result<Added, String> {
    let plan = package.plan.clone()?;
    let entries = plan.entries();
    told("Waiting for you to allow it");
    allow(host, &entries, &to_install(&package.name))?;
    let (program, before, file) = fetch(host, &plan, told)?;
    // How it is started and what it is for, from nvim-lspconfig.
    told("Finishing");
    let (command, filetypes) = package
        .lspconfig
        .as_ref()
        .and_then(|name| install::get(host, &format!("https://raw.githubusercontent.com/neovim/nvim-lspconfig/master/lsp/{name}.lua")).ok())
        .map(|bytes| lspconfig(&String::from_utf8_lossy(&bytes)))
        .unwrap_or_default();
    let arguments = started_with(&package.name, &plan, command);
    let words = words_for(&filetypes, &package.languages);
    Ok(Added {
        name: package.name.clone(),
        package: Some(package.name.clone()),
        version: package.version.clone(),
        from: plan.source().to_owned(),
        languages: package.languages.clone(),
        program,
        file,
        before,
        first_arguments: arguments.clone(),
        arguments,
        first_words: words.clone(),
        words,
        home: (!matches!(plan.install, Install::Golang { .. })).then(|| plan.home.clone()),
        entries,
        on: true,
    })
}

/// Installs or updates one of the servers the plugin knows itself, as
/// [`install`] does another.
pub fn install_built_in(host: Host, server: Server, package: &Package, roblox: bool, told: &dyn Fn(&str)) -> Result<(), String> {
    let plan = package.plan.clone()?;
    if plan.home != server.program() || plan.launch != Launch::Program(plan.home.clone()) {
        return Err("The list has it in a way this does not know".into());
    }
    told("Waiting for you to allow it");
    allow(host, &plan.entries(), &to_install(&package.name))?;
    let folder = folder_of(host)?;
    if server == Server::LuauLsp && roblox {
        told("Downloading Roblox's types");
        install::roblox_types(host, &folder)?;
    }
    fetch(host, &plan, told)?;
    std::fs::write(folder.join("programs").join(&plan.home).join(VERSION), &package.version).map_err(|error| format!("Its files could not be written: {error}"))
}

/// Where the version of a built-in server's copy is kept, in its folder.
const VERSION: &str = "version.txt";

/// The version of the plugin's copy of a built-in server, if it has one.
pub fn installed(folder: &Path, server: Server) -> Option<String> {
    std::fs::read_to_string(folder.join("programs").join(server.program()).join(VERSION)).ok().map(|version| version.trim().to_owned())
}

/// Takes the plugin's copy of a built-in server away. The server must have
/// been stopped.
pub fn remove_built_in(host: Host, server: Server) -> Result<(), String> {
    install::delete(&folder_of(host)?.join("programs").join(server.program()))
}

/// A program of the user's own, by the command that starts it, as
/// `zls` or `gopls serve`, for blocks named by `words`.
pub fn own(host: Host, command: &str, words: &[String]) -> Result<Added, String> {
    let mut parts = split(command).into_iter();
    let typed = parts.next().ok_or("Type the command that starts it")?;
    let program = registry::program_name(&typed).ok_or_else(|| format!("{typed} is not a program's name on PATH"))?;
    if words.is_empty() {
        return Err("Type the names after ``` it is for".into());
    }
    if program.len() > 40 {
        return Err("Its name is too long".into());
    }
    let arguments: Vec<String> = parts.collect();
    let entry = format!("run:{program}");
    allow(host, std::slice::from_ref(&entry), &format!("To use {program} in code blocks"))?;
    // Whether it is there at all, said now and not in the first block.
    let given: Vec<&str> = arguments.iter().map(String::as_str).collect();
    if !is_here(host, &program, &given) {
        give_back(host, std::slice::from_ref(&entry), &[]);
        return Err(missing(&program));
    }
    Ok(Added {
        name: program.clone(),
        program,
        first_arguments: arguments.clone(),
        arguments,
        words: words.to_vec(),
        first_words: words.to_vec(),
        entries: vec![entry],
        on: true,
        ..Added::default()
    })
}

/// Gives back `entries`, but for what one of `others` still needs.
pub fn give_back(host: Host, entries: &[String], others: &[Added]) {
    let needed = |entry: &&String| others.iter().any(|other| other.entries.contains(entry));
    let done: Vec<&str> = entries.iter().filter(|entry| !needed(entry)).map(String::as_str).collect();
    if !done.is_empty()
        && let Ok(desktop) = host.desktop()
    {
        let _ = desktop.give_back(&done);
    }
}

/// Deletes what was installed for `added` and gives back what it was
/// allowed, but what another server still needs. The server must have been
/// stopped.
pub fn remove(host: Host, added: &Added, others: &[Added]) -> Result<(), String> {
    if let Some(home) = &added.home {
        install::delete(&folder_of(host)?.join("programs").join(home))?;
    }
    give_back(host, &added.entries, others);
    Ok(())
}

impl Added {
    /// The key it runs by.
    pub fn key(&self) -> String {
        format!("added:{}", self.name)
    }

    /// Whether it is for so many languages, as a spelling checker is, that
    /// it steps in only where no other server does.
    pub fn is_broad(&self) -> bool {
        let mut languages: Vec<String> = self.words.iter().map(|word| language_of(word).0).collect();
        languages.sort_unstable();
        languages.dedup();
        languages.len() > 5
    }

    /// Itself, installed again: with what the user changed of `old` as they
    /// have it.
    pub fn in_place_of(mut self, old: &Self) -> Self {
        if old.arguments != old.first_arguments {
            self.arguments.clone_from(&old.arguments);
        }
        if old.words != old.first_words {
            self.words.clone_from(&old.words);
        }
        self.on = old.on;
        self
    }

    /// How it is started, with the plugin's folder at `folder`.
    pub fn spec(&self, folder: &Path) -> Spec {
        let mut arguments = self.before.clone();
        if let Some(file) = &self.file {
            arguments.push(folder.join(file).to_string_lossy().into_owned());
        }
        arguments.extend(self.arguments.iter().cloned());
        Spec { key: self.key(), program: self.program.clone(), arguments, builtin: None, initialization: Value::Null }
    }

    pub fn json(&self) -> Value {
        json!({
            "name": self.name, "package": self.package, "version": self.version, "from": self.from,
            "languages": self.languages, "program": self.program, "file": self.file, "before": self.before,
            "arguments": self.arguments, "words": self.words, "first_arguments": self.first_arguments,
            "first_words": self.first_words, "home": self.home, "entries": self.entries, "on": self.on,
        })
    }

    pub fn from_json(value: &Value) -> Option<Self> {
        let text = |key: &str| value[key].as_str().map(str::to_owned);
        let list = |key: &str| -> Vec<String> {
            value[key].as_array().map(|list| list.iter().filter_map(Value::as_str).map(str::to_owned).collect()).unwrap_or_default()
        };
        let program = text("program").and_then(|program| registry::program_name(&program))?;
        // A file is the plugin's own, and nothing outside its folder.
        let file = text("file").filter(|file| registry::within(file));
        let home = text("home").filter(|home| registry::program_name(home).as_deref() == Some(home));
        let words = |key: &str| crate::config::words(&list(key).join(" "));
        // Kept before these were, they are as they stand.
        let first = |first: &'static str, now: &'static str| if value[first].is_array() { first } else { now };
        Some(Self {
            name: text("name").filter(|name| !name.is_empty())?,
            package: text("package"),
            version: text("version").unwrap_or_default(),
            from: text("from").unwrap_or_default(),
            languages: list("languages"),
            program,
            file,
            before: list("before"),
            arguments: list("arguments"),
            words: words("words"),
            first_arguments: list(first("first_arguments", "arguments")),
            first_words: words(first("first_words", "words")),
            home,
            entries: list("entries"),
            on: value["on"].as_bool().unwrap_or(true),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nvim_lspconfig_says_how_a_server_starts() {
        let text = "---@type vim.lsp.Config\nreturn {\n  cmd = { 'yaml-language-server', '--stdio' },\n  filetypes = { 'yaml', 'yaml.docker-compose', -- a comment\n 'yaml.gitlab' },\n  root_markers = { '.git' },\n}\n";
        let (command, filetypes) = lspconfig(text);
        assert_eq!(command, Some(("yaml-language-server".to_owned(), vec!["--stdio".to_owned()])));
        assert_eq!(filetypes, ["yaml", "yaml.docker-compose", "yaml.gitlab"]);
        let multi = "return {\n  cmd = {\n    'marksman',\n    'server',\n  },\n  filetypes = { \"markdown\" },\n}";
        assert_eq!(lspconfig(multi), (Some(("marksman".to_owned(), vec!["server".to_owned()])), vec!["markdown".to_owned()]));
        // One it looks for among a project's own programs first.
        let looked = "return {\n  cmd = function(dispatchers, config)\n    local cmd = 'biome'\n    if x then\n      cmd = local_cmd\n    end\n    return vim.lsp.rpc.start({ cmd, 'lsp-proxy' }, dispatchers)\n  end,\n}";
        assert_eq!(lspconfig(looked).0, Some((String::new(), vec!["lsp-proxy".to_owned()])));
        let bare = "cmd = function(dispatchers)\n return vim.lsp.rpc.start(\n { 'ruby-lsp' },\n dispatchers)";
        assert_eq!(lspconfig(bare).0, Some(("ruby-lsp".to_owned(), Vec::new())));
        let unknown = "cmd = function(dispatchers)\n return vim.lsp.rpc.start(cmd, dispatchers)";
        assert_eq!(lspconfig(unknown).0, None);
        let variable = "return {\n  cmd = { bin_name, '--stdio' },\n}";
        assert_eq!(lspconfig(variable).0, None);
    }

    #[test]
    fn a_server_is_started_with_its_own_arguments() {
        let plan = |launch| Plan { install: Install::Npm { packages: Vec::new() }, launch, home: "x".into() };
        let start = |package: &str, launch, command: Option<&str>| {
            let command = command.map(|command| {
                let mut words = split(command);
                (words.remove(0), words)
            });
            joined(&started_with(package, &plan(launch), command))
        };
        let program = |name: &str| Launch::Program(name.into());
        assert_eq!(start("taplo", program("taplo"), Some("taplo lsp stdio")), "lsp stdio");
        assert_eq!(start("omnisharp-mono", program("omnisharp-mono"), Some("OmniSharp-Mono -z")), "-z");
        assert_eq!(start("biome", Launch::NpmBin { package: "@biomejs/biome".into(), bin: "biome".into() }, Some("\"\" lsp-proxy")), "lsp-proxy");
        // Another program's arguments are not its own.
        assert_eq!(start("cairo-language-server", program("cairo-language-server"), Some("scarb cairo-language-server /C")), "");
        assert_eq!(start("x", Launch::NpmBin { package: "x".into(), bin: "x-server".into() }, Some("y --pipe")), "--stdio");
        let script = |program| Launch::Interpreted { program, before: Vec::new(), file: "x".into() };
        assert_eq!(start("phpactor", script("php"), Some("phpactor language-server")), "language-server");
        assert_eq!(start("puppet-editor-services", script("ruby"), Some("puppet-languageserver --stdio")), "--stdio");
        assert_eq!(start("motoko-lsp", script("node"), Some("node ./server.js")), "--stdio");
        assert_eq!(start("omnisharp", script("dotnet"), None), "--languageserver --encoding utf-8 -z");
        assert_eq!(start("bsl-language-server", script("java"), Some("java -jar x")), "");
    }

    #[test]
    fn blocks_are_named_as_people_name_them() {
        let words = |filetypes: &[&str], languages: &[&str]| {
            let owned = |list: &[&str]| list.iter().map(|word| (*word).to_owned()).collect::<Vec<_>>();
            words_for(&owned(filetypes), &owned(languages)).join(" ")
        };
        assert_eq!(words(&["yaml", "yaml.gitlab"], &["YAML"]), "yaml yml");
        assert_eq!(words(&["sh"], &["Bash"]), "bash sh shell zsh ksh");
        assert_eq!(words(&[], &["C#"]), "cs csharp c#");
        assert_eq!(words(&["javascript", "javascriptreact"], &["TypeScript"]), "ts typescript js javascript jsx");
        assert_eq!(words(&["zig", "zir"], &["Zig"]), "zig zir");
        assert_eq!(language_of("yml"), ("yaml".to_owned(), "yaml".to_owned()));
        assert_eq!(language_of("zig"), ("zig".to_owned(), "zig".to_owned()));
        assert_eq!(language_of("bash"), ("shellscript".to_owned(), "sh".to_owned()));
        assert_eq!(language_of("tsx"), ("typescriptreact".to_owned(), "tsx".to_owned()));
        assert_eq!(language_of("py3"), ("python".to_owned(), "py".to_owned()));
    }

    #[test]
    fn a_command_line_is_read_and_written() {
        assert_eq!(split("  gopls  serve "), ["gopls", "serve"]);
        assert_eq!(split(r#"x --root "C:\My Files" "" a"b c"d"#), ["x", "--root", r"C:\My Files", "", "ab cd"]);
        assert!(split("  ").is_empty());
        for text in ["serve -rpc.trace", r#"--root "C:\My Files" """#] {
            assert_eq!(joined(&split(text)), text);
        }
    }

    #[test]
    fn what_an_installer_says_is_cut_to_the_point() {
        let npm = "npm error code E404\nnpm error 404 Not Found - GET https://registry.npmjs.org/x\nnpm error A complete log of this run can be found in: C:\\x.log";
        assert_eq!(complaint(npm).unwrap(), "404 Not Found - GET https://registry.npmjs.org/x");
        assert_eq!(complaint("Collecting x\nERROR: No matching distribution found for x\n\n").unwrap(), "No matching distribution found for x");
        assert_eq!(complaint("one\ntwo\n").unwrap(), "two");
        assert_eq!(complaint("\u{1b}[1m\u{1b}[31merror\u{1b}[0m: no crate \u{1b}[1mx\u{1b}[0m").unwrap(), "no crate x");
        assert_eq!(complaint(" \n"), None);
        assert!(complaint(&"e".repeat(400)).unwrap().ends_with('…'));
        assert!(stands_in("  * You intended to execute a .NET SDK command:\n      No .NET SDKs were found.\n"));
        assert!(!stands_in(npm));
        assert_eq!(missing("node"), "Needs Node.js, which is not installed");
        assert_eq!(missing("zls"), "zls was not found on this PC");
    }

    #[test]
    fn an_added_server_is_kept_and_started() {
        let added = Added {
            name: "yaml-language-server".into(),
            package: Some("yaml-language-server".into()),
            version: "2.0.0".into(),
            from: "npm".into(),
            languages: vec!["YAML".into()],
            program: "node".into(),
            file: Some("programs/mason-yaml-language-server/node_modules/yaml-language-server/bin/yaml-language-server".into()),
            before: Vec::new(),
            arguments: vec!["--stdio".into()],
            words: vec!["yaml".into(), "yml".into()],
            first_arguments: vec!["--stdio".into()],
            first_words: vec!["yaml".into(), "yml".into()],
            home: Some("mason-yaml-language-server".into()),
            entries: vec!["run:npm".into(), "run:node".into()],
            on: true,
        };
        assert_eq!(Added::from_json(&added.json()), Some(added.clone()));
        let spec = added.spec(Path::new(r"C:\data"));
        assert_eq!((spec.program.as_str(), spec.key.as_str()), ("node", "added:yaml-language-server"));
        assert_eq!(spec.arguments.len(), 2);
        assert!(spec.arguments[0].starts_with(r"C:\data") && spec.arguments[1] == "--stdio");
        // Nothing kept may reach outside the plugin's folder.
        for (file, home) in [("../../evil.js", ".."), ("C:/evil.js", "a/b"), ("/evil.js", "")] {
            let mut escaping = added.json();
            escaping["file"] = json!(file);
            escaping["home"] = json!(home);
            let read = Added::from_json(&escaping).unwrap();
            assert_eq!((read.file, read.home), (None, None));
        }
        let mut older = added.json();
        older.as_object_mut().unwrap().retain(|key, _| !key.starts_with("first"));
        assert_eq!(Added::from_json(&older), Some(added));
    }

    #[test]
    fn what_the_user_changed_outlives_an_update() {
        let list = |text: &str| split(text);
        let old = Added { arguments: list("--stdio"), first_arguments: list("--stdio"), words: list("yaml"), first_words: list("yaml yml"), on: false, ..Added::default() };
        let new = Added { arguments: list("lsp"), first_arguments: list("lsp"), words: list("yaml yml k8s"), first_words: list("yaml yml k8s"), on: true, ..Added::default() };
        let kept = new.in_place_of(&old);
        assert_eq!((kept.arguments, kept.words, kept.on), (list("lsp"), list("yaml"), false));
    }

    #[test]
    fn one_for_many_languages_is_told_from_one_for_a_few() {
        let broad = |words: &str| Added { words: split(words), ..Added::default() }.is_broad();
        assert!(!broad("ts typescript tsx mts js javascript jsx mjs cjs node"));
        assert!(!broad("go golang gomod gowork gotmpl"));
        assert!(broad("md markdown rust py js ts lua"));
        assert!(!broad(""));
    }
}
