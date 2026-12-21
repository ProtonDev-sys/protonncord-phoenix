//! Language servers the user added: found in Mason's registry and
//! installed here, or a program of their own. Each serves the blocks whose
//! fence names one of its words, before any built-in server.
//!
//! How a server is started, and which blocks it is for, come from
//! nvim-lspconfig (github.com/neovim/nvim-lspconfig), which keeps both for
//! every server the registry has; the user can change either.

use crate::{
    install,
    lsp::Spec,
    registry::{self, Install, Launch, Package},
};
use protoncord_phoenix_api::{DENIED, Host, Run};
use serde_json::{Value, json};
use std::{path::Path, time::Duration};

const REGISTRY_RELEASE: &str = "https://api.github.com/repos/mason-org/mason-registry/releases/latest";
/// Where the registry is kept in the plugin's folder, fetched again a day on.
const REGISTRY_KEPT: &str = "mason-registry.json";

/// The registry's language servers: kept from today, or else fetched from
/// its latest release, or else kept from before when it cannot be.
pub fn registry(host: Host) -> Result<Vec<Package>, String> {
    let folder = host.data_dir().map_err(|_| "the plugin's folder could not be found".to_owned())?;
    let kept = folder.join(REGISTRY_KEPT);
    let fresh = std::fs::metadata(&kept)
        .and_then(|metadata| metadata.modified())
        .ok()
        .and_then(|modified| modified.elapsed().ok())
        .is_some_and(|age| age < Duration::from_secs(24 * 60 * 60));
    let read_kept = || std::fs::read(&kept).ok().and_then(|bytes| registry::read(&bytes).ok());
    if fresh && let Some(packages) = read_kept() {
        return Ok(packages);
    }
    let fetched = (|| {
        let answer = install::get(host, REGISTRY_RELEASE, 4 << 20)?;
        let answer: Value = serde_json::from_slice(&answer).map_err(|_| "GitHub's answer was not JSON".to_owned())?;
        let url = answer["assets"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|asset| asset["name"] == "registry.json.zip")
            .and_then(|asset| asset["browser_download_url"].as_str())
            .ok_or("its release has no registry.json.zip")?
            .to_owned();
        let files = install::unzip(&install::get(host, &url, 64 << 20)?)?;
        let bytes = files.into_iter().find(|(name, _)| name == "registry.json").map(|(_, bytes)| bytes).ok_or("it holds no registry.json")?;
        let packages = registry::read(&bytes)?;
        let _ = std::fs::write(&kept, &bytes);
        Ok::<_, String>(packages)
    })();
    fetched.or_else(|error| read_kept().ok_or(error))
}

/// One server the user added.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Added {
    /// Its name, which is also how it is known here.
    pub name: String,
    /// Its name in Mason's registry, for one installed from there.
    pub package: Option<String>,
    pub version: String,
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
    /// Its folder under the plugin's `programs`, for one installed here.
    pub home: Option<String>,
    /// What it was allowed while the plugin ran, given back when it goes.
    pub entries: Vec<String>,
    pub on: bool,
}

/// How each kind of block is named to a server: its language's ID and the
/// extension of a file of it, by a word that names it.
const LANGUAGES: &[(&str, &str, &str)] = &[
    ("sh bash shell zsh ksh", "shellscript", "sh"),
    ("cs csharp c#", "csharp", "cs"),
    ("fs fsharp f#", "fsharp", "fs"),
    ("md markdown", "markdown", "md"),
    ("yml yaml", "yaml", "yaml"),
    ("py python", "python", "py"),
    ("js javascript", "javascript", "js"),
    ("ts typescript", "typescript", "ts"),
    ("rb ruby", "ruby", "rb"),
    ("rs rust", "rust", "rs"),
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
    LANGUAGES
        .iter()
        .find(|(words, _, _)| words.split(' ').any(|known| known == word))
        .map_or_else(|| (word.clone(), word.clone()), |(_, id, extension)| ((*id).to_owned(), (*extension).to_owned()))
}

/// The words a server is for, from nvim-lspconfig's file types and the
/// registry's languages, with the names blocks of them often have.
pub fn words_for(filetypes: &[String], languages: &[String]) -> Vec<String> {
    let mut typed: Vec<String> = filetypes.to_vec();
    typed.extend(languages.iter().map(|language| language.to_lowercase().replace(' ', "")));
    let mut out: Vec<String> = Vec::new();
    for word in typed {
        let aliases = LANGUAGES.iter().find(|(words, _, _)| words.split(' ').any(|known| known == word)).map(|(words, _, _)| *words);
        for word in std::iter::once(word.as_str()).chain(aliases.into_iter().flat_map(|words| words.split(' '))) {
            if !out.iter().any(|known| known == word) {
                out.push(word.to_owned());
            }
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

/// What nvim-lspconfig says of a server: what it is started with after its
/// program, and the file types it is for.
pub fn lspconfig(text: &str) -> (Option<Vec<String>>, Vec<String>) {
    let command = table(text, "cmd").and_then(strings).filter(|command| !command.is_empty()).map(|command| command[1..].to_vec());
    let filetypes = table(text, "filetypes").and_then(strings).unwrap_or_default();
    (command, filetypes)
}

/// Runs an installer, to its end: up to half an hour, as a build can take.
fn run_installer(host: Host, program: &str, arguments: &[&str], told: &dyn Fn(&str)) -> Result<(), String> {
    told(&format!("Running {program}"));
    let run = Run { timeout: Duration::from_secs(1800), max_output: 4 << 20, ..Run::new(program, arguments) };
    let ran = host.desktop().and_then(|desktop| desktop.run(&run)).map_err(|status| match status {
        protoncord_phoenix_api::NOT_FOUND => format!("{program} is not installed"),
        status => format!("{program} could not be run (status {status})"),
    })?;
    if ran.exit_code != 0 {
        let said = String::from_utf8_lossy(&ran.errors);
        let last = said.lines().rev().find(|line| !line.trim().is_empty()).unwrap_or("").trim();
        return Err(format!("{program} failed: {}", if last.is_empty() { format!("exit code {}", ran.exit_code) } else { last.chars().take(160).collect() }));
    }
    Ok(())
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
    if !crate::registry::within(&script) {
        return Err(format!("{package}'s command is outside its folder"));
    }
    Ok(script)
}

/// Installs `package` from the registry, having asked the user to allow
/// what it runs. `told` hears how it goes. Must be called within a few
/// seconds of their click, which is what lets it ask.
pub fn install(host: Host, package: &Package, told: &dyn Fn(&str)) -> Result<Added, String> {
    let plan = package.plan.clone()?;
    let entries: Vec<String> = plan.programs().iter().map(|program| format!("run:{program}")).collect();
    let asked: Vec<&str> = entries.iter().map(String::as_str).collect();
    told("Waiting for you to allow it");
    match host.desktop().and_then(|desktop| desktop.ask_permission(&asked, &format!("To install {} and use it in code blocks", package.name))) {
        Ok(()) => {}
        Err(DENIED) => return Err("not allowed".into()),
        Err(status) => return Err(format!("it could not be allowed (status {status})")),
    }
    let folder = host.data_dir().map_err(|_| "the plugin's folder could not be found".to_owned())?;
    let home = folder.join("programs").join(&plan.home);
    let _ = std::fs::remove_dir_all(&home);
    std::fs::create_dir_all(&home).map_err(|error| format!("cannot make its folder: {error}"))?;
    let home_text = home.to_string_lossy().into_owned();
    let failed = |error: String| {
        let _ = std::fs::remove_dir_all(&home);
        error
    };
    match &plan.install {
        Install::Github { url, file, strip, program, more } => {
            told(&format!("Downloading {file}"));
            let bytes = install::get(host, url, 200 << 20).map_err(failed)?;
            told("Unpacking");
            install::unpack(&home, file, &bytes, strip).map_err(failed)?;
            for (url, name) in more {
                let bytes = install::get(host, url, 64 << 20).map_err(failed)?;
                std::fs::write(home.join(name), bytes).map_err(|error| failed(format!("cannot write {name}: {error}")))?;
            }
            // The program, named as the host runs it.
            if let (Some(found), Launch::Program(name)) = (program, &plan.launch) {
                let found = home.join(found);
                let named = found.with_file_name(format!("{name}.exe"));
                std::fs::rename(&found, &named).map_err(|error| failed(format!("cannot name its program {name}.exe: {error}")))?;
            }
        }
        Install::Npm { packages } => {
            let mut arguments = vec!["install", "--prefix", &home_text, "--no-audit", "--no-fund", "--omit=dev", "--loglevel=error"];
            arguments.extend(packages.iter().map(String::as_str));
            run_installer(host, "npm", &arguments, told).map_err(failed)?;
        }
        Install::Pypi { package } => {
            run_installer(host, "python", &["-m", "venv", &home_text], told).map_err(failed)?;
            let python = home.join("Scripts").join("python.exe").to_string_lossy().into_owned();
            let arguments = ["-m", "pip", "--disable-pip-version-check", "--python", &python, "install", package];
            run_installer(host, "python", &arguments, told).map_err(failed)?;
        }
        Install::Cargo { name, version, git, features } => {
            let mut arguments = vec!["install", "--root", &home_text, "--locked"];
            match git {
                Some(git) => arguments.extend(["--git", git.as_str()]),
                None => arguments.extend(["--version", version.as_str()]),
            }
            if let Some(features) = features {
                arguments.extend(["--features", features.as_str()]);
            }
            arguments.push(name);
            run_installer(host, "cargo", &arguments, told).map_err(failed)?;
        }
        Install::Golang { module } => {
            // Go puts what it builds in the user's own folder for it, on PATH.
            let _ = std::fs::remove_dir_all(&home);
            run_installer(host, "go", &["install", module], told)?;
        }
    }
    let (program, before, file) = match &plan.launch {
        Launch::Program(program) => (program.clone(), Vec::new(), None),
        Launch::Interpreted { program, before, file } => ((*program).to_owned(), before.clone(), Some(format!("programs/{}/{file}", plan.home))),
        Launch::NpmBin { package, bin } => {
            let script = npm_bin(&home, package, bin).map_err(failed)?;
            ("node".into(), Vec::new(), Some(format!("programs/{}/{script}", plan.home)))
        }
    };
    if let Launch::Program(program) = &plan.launch
        && !matches!(plan.install, Install::Golang { .. })
        && !["", "bin", "Scripts"].iter().any(|at| home.join(at).join(format!("{program}.exe")).is_file())
    {
        return Err(failed(format!("it has no {program}.exe")));
    }
    // How it is started and what it is for, from nvim-lspconfig.
    told("Reading how it is started");
    let (command, filetypes) = package
        .lspconfig
        .as_ref()
        .and_then(|name| install::get(host, &format!("https://raw.githubusercontent.com/neovim/nvim-lspconfig/master/lsp/{name}.lua"), 1 << 20).ok())
        .map(|bytes| lspconfig(&String::from_utf8_lossy(&bytes)))
        .unwrap_or((None, Vec::new()));
    let arguments = command.unwrap_or_else(|| if matches!(plan.install, Install::Npm { .. }) { vec!["--stdio".into()] } else { Vec::new() });
    let home = (!matches!(plan.install, Install::Golang { .. })).then(|| plan.home.clone());
    Ok(Added {
        name: package.name.clone(),
        package: Some(package.name.clone()),
        version: package.version.clone(),
        program,
        file,
        before,
        arguments,
        words: words_for(&filetypes, &package.languages),
        home,
        entries,
        on: true,
    })
}

/// A program of the user's own, by the command that starts it, as
/// `zls` or `gopls serve`, for blocks named by `words`.
pub fn own(host: Host, command: &str, words: &[String]) -> Result<Added, String> {
    let mut parts = command.split_whitespace();
    let typed = parts.next().ok_or("type the program that starts it")?;
    let program = crate::registry::program_name(typed).ok_or_else(|| format!("{typed} is not a program's name on PATH"))?;
    if words.is_empty() {
        return Err("name the blocks it is for, as the words after ```".into());
    }
    let entry = format!("run:{program}");
    match host.desktop().and_then(|desktop| desktop.ask_permission(&[&entry], &format!("To use {program} in code blocks"))) {
        Ok(()) => {}
        Err(DENIED) => return Err("not allowed".into()),
        Err(status) => return Err(format!("it could not be allowed (status {status})")),
    }
    Ok(Added {
        name: program.clone(),
        package: None,
        version: String::new(),
        program,
        file: None,
        before: Vec::new(),
        arguments: parts.map(str::to_owned).collect(),
        words: words.to_vec(),
        home: None,
        entries: vec![entry],
        on: true,
    })
}

/// Deletes what was installed for `added` and gives back what it was
/// allowed, but what another server still runs.
pub fn remove(host: Host, added: &Added, others: &[Added]) -> Result<(), String> {
    if let Some(home) = &added.home {
        let folder = host.data_dir().map_err(|_| "the plugin's folder could not be found".to_owned())?;
        let home = folder.join("programs").join(home);
        // A server just stopped may still be ending, its files in use.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while home.exists() {
            match std::fs::remove_dir_all(&home) {
                Ok(()) => break,
                Err(error) if std::time::Instant::now() > deadline => return Err(format!("cannot delete it: {error}")),
                Err(_) => std::thread::sleep(std::time::Duration::from_millis(250)),
            }
        }
    }
    let kept: Vec<&str> = added
        .entries
        .iter()
        .filter(|entry| !others.iter().any(|other| other.entries.contains(entry)))
        .map(String::as_str)
        .collect();
    if !kept.is_empty()
        && let Ok(desktop) = host.desktop()
    {
        let _ = desktop.give_back(&kept);
    }
    Ok(())
}

impl Added {
    /// The key it runs by.
    pub fn key(&self) -> String {
        format!("added:{}", self.name)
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
            "name": self.name, "package": self.package, "version": self.version, "program": self.program,
            "file": self.file, "before": self.before, "arguments": self.arguments, "words": self.words,
            "home": self.home, "entries": self.entries, "on": self.on,
        })
    }

    pub fn from_json(value: &Value) -> Option<Self> {
        let text = |key: &str| value[key].as_str().map(str::to_owned);
        let list = |key: &str| value[key].as_array().map(|list| list.iter().filter_map(Value::as_str).map(str::to_owned).collect()).unwrap_or_default();
        let program = text("program").and_then(|program| crate::registry::program_name(&program))?;
        // A file is the plugin's own, and nothing outside its folder.
        let file = text("file").filter(|file| !file.contains("..") && !file.contains(':') && !file.starts_with(['/', '\\']));
        let home = text("home").filter(|home| !home.contains(['/', '\\', ':']) && home != ".." && !home.is_empty());
        Some(Self {
            name: text("name").filter(|name| !name.is_empty())?,
            package: text("package"),
            version: text("version").unwrap_or_default(),
            program,
            file,
            before: list("before"),
            arguments: list("arguments"),
            words: crate::config::words(&list("words").join(" ")),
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
        assert_eq!(command, Some(vec!["--stdio".to_owned()]));
        assert_eq!(filetypes, ["yaml", "yaml.docker-compose", "yaml.gitlab"]);
        let multi = "return {\n  cmd = {\n    'marksman',\n    'server',\n  },\n  filetypes = { \"markdown\" },\n}";
        assert_eq!(lspconfig(multi), (Some(vec!["server".to_owned()]), vec!["markdown".to_owned()]));
        let computed = "return {\n  cmd = function(dispatchers, config)\n    return vim.lsp.rpc.start({ 'x' })\n  end,\n}";
        assert_eq!(lspconfig(computed).0, None);
        let variable = "return {\n  cmd = { bin_name, '--stdio' },\n}";
        assert_eq!(lspconfig(variable).0, None);
    }

    #[test]
    fn blocks_are_named_as_people_name_them() {
        assert_eq!(words_for(&["yaml".into()], &["YAML".into()]), ["yaml", "yml"]);
        assert_eq!(words_for(&["sh".into()], &["Bash".into()])[..3], ["sh", "bash", "shell"]);
        assert_eq!(words_for(&[], &["C#".into()]), ["c#", "cs", "csharp"]);
        assert_eq!(language_of("yml"), ("yaml".to_owned(), "yaml".to_owned()));
        assert_eq!(language_of("zig"), ("zig".to_owned(), "zig".to_owned()));
        assert_eq!(language_of("bash"), ("shellscript".to_owned(), "sh".to_owned()));
    }

    #[test]
    fn an_added_server_is_kept_and_started() {
        let added = Added {
            name: "yaml-language-server".into(),
            package: Some("yaml-language-server".into()),
            version: "2.0.0".into(),
            program: "node".into(),
            file: Some("programs/mason-yaml-language-server/node_modules/yaml-language-server/bin/yaml-language-server".into()),
            before: Vec::new(),
            arguments: vec!["--stdio".into()],
            words: vec!["yaml".into(), "yml".into()],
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
        let mut escaping = added.json();
        escaping["file"] = json!("../../evil.js");
        escaping["home"] = json!("..");
        let read = Added::from_json(&escaping).unwrap();
        assert_eq!((read.file, read.home), (None, None));
    }
}
