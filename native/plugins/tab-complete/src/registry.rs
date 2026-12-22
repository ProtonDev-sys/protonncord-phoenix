//! Mason's registry of language servers (github.com/mason-org/mason-registry),
//! which Neovim's users install their servers from: each server's name,
//! languages and where it comes from. Searched here, and read into a plan
//! to install one on Windows and start it: files from a GitHub release, Open
//! VSX or a site of its maker's, or a package from npm, PyPI, crates.io,
//! NuGet, RubyGems or Go's.

use serde_json::Value;

/// One server of the registry, as far as it can be installed here.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Package {
    pub name: String,
    pub description: String,
    pub languages: Vec<String>,
    pub version: String,
    /// Its name among nvim-lspconfig's servers, which says how it is started.
    pub lspconfig: Option<String>,
    /// How it is installed, or in a few words why it cannot be.
    pub plan: Result<Plan, String>,
}

/// How a server is installed and started.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Plan {
    pub install: Install,
    pub launch: Launch,
    /// The name of its folder under the plugin's `programs`.
    pub home: String,
}

/// A file downloaded, by its URL and the name it is kept by.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Download {
    pub url: String,
    pub name: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Install {
    /// Files downloaded, each unpacked when it is an archive: where they
    /// are from, for the user; the folder of the first that is the
    /// server's, which is unpacked as its own; and where its program is
    /// then, when it is to be named as it is run.
    Files { from: String, files: Vec<Download>, strip: String, program: Option<String> },
    /// npm packages, the server's first.
    Npm { packages: Vec<String> },
    /// A Python package, in an environment of its own.
    Pypi { package: String },
    /// A crate, built by cargo, from its repository when it has one there,
    /// with the features it needs.
    Cargo { name: String, version: String, git: Option<String>, features: Option<String> },
    /// A Go module, built by `go install`.
    Golang { module: String },
    /// A .NET tool.
    Nuget { package: String, version: String },
    /// Ruby gems, the server's first, each with its version if it has one.
    Gem { packages: Vec<String> },
}

/// What is run to start the server.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Launch {
    /// A program of its own, by its name under `run`: the host finds it in
    /// its folder, or on `PATH`.
    Program(String),
    /// A file of its folder run by another program, as `node` runs a
    /// script: the interpreter, what comes before the file, and the file.
    Interpreted { program: &'static str, before: Vec<String>, file: String },
    /// An npm package's command, by its name in the package's `bin`.
    NpmBin { package: String, bin: String },
}

/// Whether `path` is a path within a folder: no drive, no root, no `..`.
pub fn within(path: &str) -> bool {
    !path.is_empty()
        && !path.contains(':')
        && std::path::Path::new(path).components().all(|part| matches!(part, std::path::Component::Normal(_)))
}

/// Whether `name` is a file's name alone.
fn plain(name: &str) -> bool {
    within(name) && !name.contains(['/', '\\']) && !name.starts_with('.')
}

/// `plan`, when every name the registry gave it stays in its folder.
fn checked(plan: Plan) -> Result<Plan, String> {
    let mut paths: Vec<&str> = Vec::new();
    if let Install::Files { files, program, .. } = &plan.install {
        paths.extend(program.as_deref());
        if let Some(file) = files.iter().find(|file| !plain(&file.name) || !file.url.starts_with("https://")) {
            return Err(format!("{} has no place here", file.name));
        }
    }
    if let Launch::Interpreted { file, .. } = &plan.launch {
        paths.push(file);
    }
    if program_name(&plan.home).as_deref() != Some(plan.home.as_str()) {
        return Err(format!("{} is not a folder name it can use", plan.home));
    }
    match paths.into_iter().find(|path| !within(path)) {
        Some(path) => Err(format!("{path} is outside its folder")),
        None => Ok(plan),
    }
}

/// The hosts the plugin's manifest lists for GitHub's downloads.
const GITHUB: &str = "github.com";
/// The host another sends its downloads on to.
const SENT_ON: [(&str, &str); 2] =
    [("open-vsx.org", "openvsx.eclipsecontent.org"), ("download.jetbrains.com", "download-cdn.jetbrains.com")];

impl Plan {
    /// The programs it runs, to install it and to start it, each once.
    pub fn programs(&self) -> Vec<String> {
        let mut programs: Vec<String> = self.installer().map(|installer| vec![installer.to_owned()]).unwrap_or_default();
        let started = match &self.launch {
            Launch::Program(program) => program.clone(),
            Launch::Interpreted { program, .. } => (*program).to_owned(),
            Launch::NpmBin { .. } => "node".into(),
        };
        if !programs.contains(&started) {
            programs.push(started);
        }
        programs
    }

    /// The program that installs it, when that is not the plugin itself.
    pub fn installer(&self) -> Option<&'static str> {
        match self.install {
            Install::Files { .. } => None,
            Install::Npm { .. } => Some("npm"),
            Install::Pypi { .. } => Some("python"),
            Install::Cargo { .. } => Some("cargo"),
            Install::Golang { .. } => Some("go"),
            Install::Nuget { .. } => Some("dotnet"),
            Install::Gem { .. } => Some("gem"),
        }
    }

    /// What the user is asked to allow for it, past the manifest's: the
    /// programs it runs and the sites it is downloaded from.
    pub fn entries(&self) -> Vec<String> {
        let mut entries: Vec<String> = self.programs().iter().map(|program| format!("run:{program}")).collect();
        if let Install::Files { files, .. } = &self.install {
            for host in files.iter().filter_map(|file| file.url.strip_prefix("https://")?.split('/').next()).filter(|host| *host != GITHUB) {
                let on = SENT_ON.iter().find(|(from, _)| *from == host).map(|(_, to)| *to);
                for host in std::iter::once(host).chain(on) {
                    let entry = format!("net:{host}");
                    if !entries.contains(&entry) {
                        entries.push(entry);
                    }
                }
            }
        }
        entries
    }

    /// Where it comes from, in a word or two.
    pub fn source(&self) -> &str {
        match &self.install {
            Install::Files { from, .. } => from,
            Install::Npm { .. } => "npm",
            Install::Pypi { .. } => "PyPI",
            Install::Cargo { .. } => "crates.io",
            Install::Golang { .. } => "Go",
            Install::Nuget { .. } => "NuGet",
            Install::Gem { .. } => "RubyGems",
        }
    }
}

/// Fills in a registry template: `{{version}}`, `{{ version | strip_prefix "v" }}`,
/// and what the Windows file says, as `{{source.asset.file}}` and
/// `{{source.asset.bin.lsp}}`, filled in too. `None` for anything else.
fn fill(template: &str, version: &str, asset: &Value) -> Option<String> {
    fill_at(template, version, asset, 0)
}

fn fill_at(template: &str, version: &str, asset: &Value, depth: u8) -> Option<String> {
    if depth > 4 {
        return None;
    }
    let mut out = String::new();
    let mut rest = template;
    while let Some(open) = rest.find("{{") {
        out.push_str(&rest[..open]);
        let close = rest[open..].find("}}")? + open;
        let inner = rest[open + 2..close].trim();
        let mut parts = inner.split('|').map(str::trim);
        let name = parts.next()?;
        let mut value = if name == "version" {
            version.to_owned()
        } else {
            let path = name.strip_prefix("source.asset.").or_else(|| name.strip_prefix("source.download."))?;
            let found = path.split('.').try_fold(asset, |value, key| value.get(key))?.as_str()?;
            let filled = fill_at(found, version, asset, depth + 1)?;
            // A file is named without the folder it is put in.
            if path == "file" { filled.split(':').next().unwrap_or("").to_owned() } else { filled }
        };
        for filter in parts {
            let (name, argument) = filter.split_once(' ')?;
            let argument = argument.trim().trim_matches('"');
            value = match name {
                "strip_prefix" => value.strip_prefix(argument).unwrap_or(&value).to_owned(),
                "strip_suffix" => value.strip_suffix(argument).unwrap_or(&value).to_owned(),
                _ => return None,
            };
        }
        out.push_str(&value);
        rest = &rest[close + 2..];
    }
    out.push_str(rest);
    Some(out)
}

/// The one of what a source offers (a list of them, or one alone) that is
/// for 64-bit Windows, or for everything when it says no target.
fn for_windows(offered: &Value) -> Option<&Value> {
    let fits = |target: &str| matches!(target, "win" | "win_x64");
    let is_for = |one: &Value| match &one["target"] {
        Value::String(target) => fits(target),
        Value::Array(targets) => targets.iter().filter_map(Value::as_str).any(fits),
        _ => false,
    };
    let all = match offered {
        Value::Array(all) => all.as_slice(),
        one @ Value::Object(_) => std::slice::from_ref(one),
        _ => &[],
    };
    all.iter().find(|one| is_for(one)).or_else(|| all.iter().find(|one| one["target"].is_null()))
}

/// `pkg:type/namespace/name@version`, and what follows `?` or `#`.
fn purl(id: &str) -> Option<(&str, &str, &str)> {
    let rest = id.strip_prefix("pkg:")?;
    let (kind, rest) = rest.split_once('/')?;
    let rest = rest.split(['?', '#']).next()?;
    let (name, version) = rest.rsplit_once('@')?;
    Some((kind, name, version))
}

/// `text` with its `%40` and the like as the characters they stand for.
fn decoded(text: &str) -> String {
    let mut out = Vec::with_capacity(text.len());
    let mut bytes = text.as_bytes();
    while let [first, rest @ ..] = bytes {
        let pair = (*first == b'%').then(|| rest.get(..2)).flatten();
        match pair.and_then(|pair| u8::from_str_radix(std::str::from_utf8(pair).ok()?, 16).ok()) {
            Some(byte) => {
                out.push(byte);
                bytes = &rest[2..];
            }
            None => {
                out.push(*first);
                bytes = rest;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// `text` as part of a URL's path.
fn encoded(text: &str) -> String {
    let mut out = String::new();
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || b"-._~/+@".contains(&byte) {
            out.push(char::from(byte));
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

/// A program's name as the host takes it: lowercase, and nothing more
/// than letters, digits, `-`, `_` and `.`.
pub fn program_name(name: &str) -> Option<String> {
    let name = name.to_ascii_lowercase();
    let name = name.strip_suffix(".exe").unwrap_or(&name).to_owned();
    let fits = (1..=64).contains(&name.len())
        && name.bytes().all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || matches!(byte, b'-' | b'_' | b'.'))
        && name.as_bytes()[0].is_ascii_alphanumeric()
        && !name.ends_with('.')
        && !name.contains("..")
        && ![".com", ".cmd", ".bat"].iter().any(|extension| name.ends_with(extension));
    fits.then_some(name)
}

/// The server among a package's programs: the one named as servers are, as
/// `pyright-langserver` beside `pyright`, or else the one nvim-lspconfig
/// calls the server by, or else the one named as the package, or else the
/// first.
fn server_of<'a>(package: &str, lspconfig: Option<&str>, bins: &'a [(String, String)]) -> Option<&'a (String, String)> {
    let rank = |bin: &str| {
        let bin = bin.to_ascii_lowercase();
        let other = ["mcp", "debug", "dap"].iter().any(|other| bin.contains(other));
        if other {
            5
        } else if ["langserver", "language-server", "language_server", "languageserver"].iter().any(|named| bin.contains(named)) {
            0
        } else if ["lsp", "-ls", "_ls", "-server"].iter().any(|named| bin.ends_with(named)) {
            1
        } else if Some(bin.as_str()) == lspconfig {
            2
        } else if bin == package {
            3
        } else {
            4
        }
    };
    bins.iter().min_by_key(|(bin, _)| (rank(bin), bin != package))
}

/// What a program that is a file of a server's is run by.
fn interpreted(how: &str, file: String) -> Option<Launch> {
    let (program, before) = match how {
        "node" => ("node", Vec::new()),
        "java-jar" => ("java", vec!["-jar".to_owned()]),
        "dotnet" => ("dotnet", Vec::new()),
        "python" => ("python", Vec::new()),
        "php" => ("php", Vec::new()),
        "ruby" => ("ruby", Vec::new()),
        _ => return None,
    };
    Some(Launch::Interpreted { program, before, file })
}

/// Whether a file is one that is unpacked.
fn is_archive(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    [".zip", ".vsix", ".gz", ".tgz"].iter().any(|extension| lower.ends_with(extension))
}

/// The plan for a server that is `files` downloaded, the first of which may
/// be put in `folder`, and started as `bin` says.
fn from_files(package: &str, bin_name: &str, bin: &str, from: &str, files: Vec<Download>, folder: &str) -> Result<Plan, String> {
    let first = files.first().ok_or("It has no file to download")?;
    let lower = first.name.to_ascii_lowercase();
    if [".xz", ".bz2", ".7z", ".tar", ".msi", ".rar", ".zst"].iter().any(|extension| lower.ends_with(extension)) {
        return Err(format!("Its release is {}, which cannot be unpacked here", first.name));
    }
    let (how, path) = bin.split_once(':').filter(|(how, _)| !how.contains(['/', '.'])).unwrap_or(("", bin));
    let path = path.strip_prefix(folder).unwrap_or(path).trim_start_matches(['/', '.']).to_owned();
    if !matches!(how, "" | "exec") {
        let launch = interpreted(how, path).ok_or_else(|| format!("It runs with {how}, which cannot be started here"))?;
        let install = Install::Files { from: from.to_owned(), files, strip: String::new(), program: None };
        return Ok(Plan { install, launch, home: format!("mason-{package}") });
    }
    let program = program_name(bin_name).ok_or_else(|| format!("{bin_name} is not a name it can be run by"))?;
    let file_name = path.rsplit('/').next().unwrap_or(&path);
    let extension = [".exe", ".cmd", ".bat"].into_iter().find(|extension| file_name.to_ascii_lowercase().ends_with(extension));
    let extension = extension.ok_or("It has no program for Windows")?;
    // The host finds it at the top of its folder or in `bin`: the folder it
    // is in, or the one above its `bin`, is unpacked as the server's own,
    // and the program is named as it is run.
    let at = path.strip_suffix(file_name).unwrap_or("").trim_end_matches('/');
    let (strip, inside) = match at.strip_suffix("/bin") {
        _ if at == "bin" => ("", "bin/"),
        Some(above) => (above, "bin/"),
        None => (at, ""),
    };
    let named = file_name.eq_ignore_ascii_case(&format!("{program}{extension}"));
    let renamed = (!named).then(|| format!("{inside}{file_name}"));
    let install = Install::Files { from: from.to_owned(), files, strip: strip.to_owned(), program: renamed };
    Ok(Plan { install, launch: Launch::Program(program.clone()), home: program })
}

/// The plan for one package, or why there is none on Windows.
fn plan(package: &Value, version: &str, bin_name: &str, bin: &str) -> Result<Plan, String> {
    let source = &package["source"];
    let id = source["id"].as_str().unwrap_or("");
    let own_name = package["name"].as_str().unwrap_or("");
    let (kind, name, _) = purl(id).ok_or("It is not of a kind this can read")?;
    if let Some(message) = package["deprecation"]["message"].as_str() {
        return Err(format!("No longer kept up: {message}"));
    }
    if let Some(platforms) = source["supported_platforms"].as_array()
        && !platforms.iter().filter_map(Value::as_str).any(|platform| platform.starts_with("win"))
    {
        return Err("Does not run on Windows".into());
    }
    let own = || program_name(bin_name).ok_or_else(|| format!("{bin_name} is not a name it can be run by"));
    let none = "Has no release for Windows";
    match kind {
        "github" => {
            if source["asset"].is_null() {
                return Err("Has to be built from its source".into());
            }
            let asset = for_windows(&source["asset"]).ok_or(none)?;
            let listed: Vec<&str> = match &asset["file"] {
                Value::String(file) => vec![file],
                Value::Array(files) => files.iter().filter_map(Value::as_str).collect(),
                _ => return Err(none.into()),
            };
            let mut folder = String::new();
            let mut files = Vec::new();
            for (at, file) in listed.into_iter().enumerate() {
                let file = fill(file, version, asset).ok_or("Its file's name could not be worked out")?;
                // `file:folder/` puts it in a folder; it is unpacked at the
                // top here.
                let (file, inside) = file.split_once(':').unwrap_or((&file, ""));
                if at == 0 {
                    folder = inside.to_owned();
                }
                let url = format!("https://github.com/{name}/releases/download/{}/{}", encoded(version), encoded(file));
                files.push(Download { url, name: file.to_owned() });
            }
            let bin = fill(bin, version, asset).ok_or("Its program's name could not be worked out")?;
            from_files(own_name, bin_name, &bin, "GitHub", files, &folder)
        }
        "openvsx" => {
            let offered = for_windows(&source["download"]).ok_or(none)?;
            let file = offered["file"].as_str().and_then(|file| fill(file, version, offered)).ok_or(none)?;
            let url = format!("https://open-vsx.org/api/{name}/{}/file/{}", encoded(version), encoded(&file));
            let bin = fill(bin, version, offered).ok_or("Its program's name could not be worked out")?;
            from_files(own_name, bin_name, &bin, "Open VSX", vec![Download { url, name: file }], "")
        }
        "generic" => {
            let offered = for_windows(&source["download"]).ok_or(none)?;
            let mut files = offered["files"]
                .as_object()
                .into_iter()
                .flatten()
                .map(|(name, url)| Some(Download { url: fill(url.as_str()?, version, offered)?, name: name.clone() }))
                .collect::<Option<Vec<_>>>()
                .ok_or("Its file's name could not be worked out")?;
            // The archive the server is in, before what it needs with it.
            files.sort_by_key(|file| !is_archive(&file.name));
            let from = files.first().and_then(|file| file.url.strip_prefix("https://")?.split('/').next()).ok_or(none)?.to_owned();
            let bin = fill(bin, version, offered).ok_or("Its program's name could not be worked out")?;
            from_files(own_name, bin_name, &bin, &from, files, "")
        }
        "npm" => {
            let mut packages = vec![format!("{}@{version}", decoded(name))];
            packages.extend(source["extra_packages"].as_array().into_iter().flatten().filter_map(Value::as_str).map(str::to_owned));
            let bin = bin.strip_prefix("npm:").unwrap_or(bin_name).to_owned();
            Ok(Plan {
                install: Install::Npm { packages },
                launch: Launch::NpmBin { package: decoded(name), bin },
                home: format!("mason-{own_name}"),
            })
        }
        "pypi" => {
            let program = own()?;
            let extra = source["extra"].as_str().map(|extra| format!("[{extra}]")).unwrap_or_default();
            Ok(Plan {
                install: Install::Pypi { package: format!("{}{extra}=={version}", decoded(name)) },
                launch: Launch::Program(program.clone()),
                home: program,
            })
        }
        "cargo" => {
            let program = own()?;
            let query = |key: &str| {
                id.split_once('?')
                    .and_then(|(_, query)| query.split('&').find_map(|pair| pair.strip_prefix(key)?.strip_prefix('=')))
                    .map(decoded)
            };
            Ok(Plan {
                install: Install::Cargo {
                    name: decoded(name),
                    version: version.to_owned(),
                    git: query("repository_url"),
                    features: query("features"),
                },
                launch: Launch::Program(program.clone()),
                home: program,
            })
        }
        "golang" => {
            let program = own()?;
            let module = match id.split_once('#') {
                Some((_, sub)) => format!("{}/{}@{version}", decoded(name), sub),
                None => format!("{}@{version}", decoded(name)),
            };
            Ok(Plan { install: Install::Golang { module }, launch: Launch::Program(program.clone()), home: program })
        }
        "nuget" => {
            let program = own()?;
            let install = Install::Nuget { package: decoded(name), version: version.to_owned() };
            Ok(Plan { install, launch: Launch::Program(program.clone()), home: program })
        }
        "gem" => {
            let program = own()?;
            let mut packages = vec![format!("{}:{version}", decoded(name))];
            packages.extend(source["extra_packages"].as_array().into_iter().flatten().filter_map(Value::as_str).map(str::to_owned));
            Ok(Plan { install: Install::Gem { packages }, launch: Launch::Program(program.clone()), home: program })
        }
        "opam" => Err("Comes from opam, which cannot be used here".into()),
        "luarocks" => Err("Comes from LuaRocks, which cannot be used here".into()),
        "composer" => Err("Comes from Composer, which cannot be used here".into()),
        _ => Err("Comes from a place that cannot be used here".into()),
    }
}

/// The language servers of the registry, as JSON.
pub fn read(json: &[u8]) -> Result<Vec<Package>, String> {
    let all: Vec<Value> = serde_json::from_slice(json).map_err(|_| "The list of servers is damaged".to_owned())?;
    Ok(all
        .iter()
        .filter(|package| package["categories"].as_array().is_some_and(|categories| categories.iter().any(|category| category == "LSP")))
        .filter_map(|package| {
            let name = package["name"].as_str()?.to_owned();
            let version = decoded(purl(package["source"]["id"].as_str()?)?.2);
            let lspconfig = package["neovim"]["lspconfig"].as_str().map(str::to_owned);
            let bins: Vec<(String, String)> = package["bin"]
                .as_object()
                .map(|bins| bins.iter().filter_map(|(name, how)| Some((name.clone(), how.as_str()?.to_owned()))).collect())
                .unwrap_or_default();
            let plan = match server_of(&name, lspconfig.as_deref(), &bins) {
                Some((bin_name, bin)) => plan(package, &version, bin_name, bin).and_then(checked),
                None => Err("Has no program to run".into()),
            };
            Some(Package {
                description: package["description"].as_str().unwrap_or("").split_whitespace().collect::<Vec<_>>().join(" "),
                languages: package["languages"].as_array().into_iter().flatten().filter_map(Value::as_str).map(str::to_owned).collect(),
                name,
                version,
                lspconfig,
                plan,
            })
        })
        .collect())
}

/// The version as the user is shown it: without what comes before its
/// number, as in `kotlin-lsp/v271.3588.0`.
pub fn shown_version(version: &str) -> &str {
    let last = version.rsplit(['/', '@']).next().unwrap_or(version);
    let bare = last.strip_prefix("lsp-").unwrap_or(last);
    match bare.strip_prefix('v') {
        Some(number) if number.starts_with(|c: char| c.is_ascii_digit()) => number,
        _ => bare,
    }
}

/// Whether `version` comes after `than`: by the numbers in each, in order.
/// Of two without a number, one that is another.
pub fn is_newer(version: &str, than: &str) -> bool {
    let numbers = |version: &str| -> Vec<u64> {
        shown_version(version).split(|c: char| !c.is_ascii_digit()).filter(|part| !part.is_empty()).filter_map(|part| part.parse().ok()).collect()
    };
    let (mut new, mut old) = (numbers(version), numbers(than));
    if new.is_empty() || old.is_empty() {
        return version != than;
    }
    let length = new.len().max(old.len());
    new.resize(length, 0);
    old.resize(length, 0);
    new > old
}

/// The server most people use for their language, where it has several:
/// first among those found for it.
const USUAL: [&str; 26] = [
    "ansible-language-server",
    "bash-language-server",
    "clangd",
    "css-lsp",
    "dockerfile-language-server",
    "elixir-ls",
    "gopls",
    "haskell-language-server",
    "html-lsp",
    "intelephense",
    "jdtls",
    "json-lsp",
    "kotlin-lsp",
    "lua-language-server",
    "luau-lsp",
    "marksman",
    "powershell-editor-services",
    "pyright",
    "roslyn-language-server",
    "ruby-lsp",
    "rust-analyzer",
    "taplo",
    "terraform-ls",
    "typescript-language-server",
    "yaml-language-server",
    "zls",
];

/// The servers that fit `query` best, best first: by name, then language,
/// then description; those that can be installed here before the rest.
pub fn search<'a>(packages: &'a [Package], query: &str, most: usize) -> Vec<&'a Package> {
    let query = query.trim().to_lowercase();
    if query.is_empty() {
        return Vec::new();
    }
    // As people name some languages, and the registry another way.
    let query = match query.as_str() {
        "js" => "javascript",
        "ts" => "typescript",
        "py" => "python",
        "rb" => "ruby",
        "rs" => "rust",
        "yml" => "yaml",
        "cpp" | "cxx" => "c++",
        "cs" | "csharp" => "c#",
        "fsharp" => "f#",
        "golang" => "go",
        "sh" | "shell" => "bash",
        "md" => "markdown",
        "kt" => "kotlin",
        "hs" => "haskell",
        "ps1" => "powershell",
        "tex" => "latex",
        query => query,
    };
    let score = |package: &Package| -> Option<u8> {
        let name = package.name.to_lowercase();
        let languages: Vec<String> = package.languages.iter().map(|language| language.to_lowercase()).collect();
        Some(if name == query {
            0
        } else if languages.iter().any(|language| language == query) {
            1
        } else if name.starts_with(query) {
            2
        } else if name.contains(query) {
            3
        } else if languages.iter().any(|language| language.starts_with(query)) {
            4
        } else if query.len() >= 3 && package.description.to_lowercase().contains(query) {
            5
        } else {
            return None;
        })
    };
    let mut found: Vec<(u8, &Package)> = packages.iter().filter_map(|package| Some((score(package)?, package))).collect();
    // Among as good, the usual one, then one named for what was asked,
    // then one for fewer languages (a server for it, not a spelling checker
    // for all), then by name.
    let rank = |package: &Package| {
        (!USUAL.contains(&package.name.as_str()), !package.name.to_lowercase().contains(query), package.languages.len())
    };
    found.sort_by(|a, b| {
        a.1.plan.is_err().cmp(&b.1.plan.is_err()).then_with(|| a.0.cmp(&b.0)).then_with(|| rank(a.1).cmp(&rank(b.1))).then_with(|| a.1.name.cmp(&b.1.name))
    });
    found.into_iter().take(most).map(|(_, package)| package).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const REGISTRY: &str = r#"[
        { "name": "zls", "description": "Zig LSP.", "languages": ["Zig"], "categories": ["LSP"],
          "source": { "id": "pkg:github/zigtools/zls@0.17.1", "asset": [
            { "target": "linux_x64", "file": "zls-x86_64-linux.tar.xz", "bin": "zls" },
            { "target": "win_x64", "file": "zls-x86_64-windows.zip", "bin": "zls.exe" } ] },
          "bin": { "zls": "{{source.asset.bin}}" }, "neovim": { "lspconfig": "zls" } },
        { "name": "lua-language-server", "description": "A language server that offers Lua language support.", "languages": ["Lua"], "categories": ["LSP"],
          "source": { "id": "pkg:github/LuaLS/lua-language-server@3.19.4", "asset": [
            { "target": "win_x64", "file": "lua-language-server-{{version}}-win32-x64.zip:libexec/", "bin": "exec:libexec/bin/lua-language-server.exe" } ] },
          "bin": { "lua-language-server": "{{source.asset.bin}}" }, "neovim": { "lspconfig": "lua_ls" } },
        { "name": "marksman", "description": "Markdown LSP.", "languages": ["Markdown"], "categories": ["LSP"],
          "source": { "id": "pkg:github/artempyanykh/marksman@2026-12-18", "asset": [ { "target": "win_x64", "file": "marksman.exe" } ] },
          "bin": { "marksman": "{{source.asset.file}}" } },
        { "name": "yaml-language-server", "description": "Language Server for YAML Files.", "languages": ["YAML"], "categories": ["LSP"],
          "source": { "id": "pkg:npm/yaml-language-server@2.0.0" }, "bin": { "yaml-language-server": "npm:yaml-language-server" },
          "neovim": { "lspconfig": "yamlls" } },
        { "name": "pyright", "description": "Static type checker for Python.", "languages": ["Python"], "categories": ["LSP"],
          "source": { "id": "pkg:npm/pyright@1.1.414" }, "bin": { "pyright": "npm:pyright", "pyright-langserver": "npm:pyright-langserver" } },
        { "name": "tsc", "description": "TypeScript.", "languages": ["TypeScript"], "categories": ["LSP"],
          "source": { "id": "pkg:npm/%40typescript/native@7.0.0", "extra_packages": ["typescript"] }, "bin": { "tsc": "npm:tsc" } },
        { "name": "python-lsp-server", "description": "Fork of the python-language-server project.", "languages": ["Python"], "categories": ["LSP"],
          "source": { "id": "pkg:pypi/python-lsp-server@1.12.0", "extra": "all" }, "bin": { "pylsp": "pypi:pylsp" } },
        { "name": "gopls", "description": "gopls is the official language server for Go.", "languages": ["Go"], "categories": ["LSP"],
          "source": { "id": "pkg:golang/golang.org/x/tools/gopls@v0.25.0" }, "bin": { "gopls": "golang:gopls" } },
        { "name": "taplo", "description": "A TOML toolkit.", "languages": ["TOML"], "categories": ["LSP"],
          "source": { "id": "pkg:cargo/taplo-cli@0.9.3?features=lsp%2Ccli&repository_url=https%3A//github.com/tamasfe/taplo" }, "bin": { "taplo": "cargo:taplo" } },
        { "name": "clangd", "description": "C/C++.", "languages": ["C", "C++"], "categories": ["LSP"],
          "source": { "id": "pkg:github/clangd/clangd@21.1.0", "asset": [
            { "target": "win_x64", "file": "clangd-windows-{{version}}.zip", "bin": "clangd_{{version}}/bin/clangd.exe" } ] },
          "bin": { "clangd": "{{source.asset.bin}}" } },
        { "name": "zig-xz", "description": "An archive this cannot unpack.", "languages": ["Zig"], "categories": ["LSP"],
          "source": { "id": "pkg:github/x/zig-xz@1.0", "asset": [ { "target": "win_x64", "file": "z.tar.xz", "bin": "z.exe" } ] },
          "bin": { "zig-xz": "{{source.asset.bin}}" } },
        { "name": "helm-ls", "description": "Helm.", "languages": ["Helm"], "categories": ["LSP"],
          "source": { "id": "pkg:github/mrjosh/helm-ls@v0.5.5", "asset": [ { "target": "win_x64", "file": "helm_ls_windows_amd64.exe" } ] },
          "bin": { "helm_ls": "{{source.asset.file}}" } },
        { "name": "ltex", "description": "Grammar.", "languages": ["Markdown"], "categories": ["LSP"],
          "source": { "id": "pkg:github/valentjn/ltex@16.0.0", "asset": [ { "target": "win", "file": "ltex-{{version}}-windows-x64.zip",
            "bin": { "lsp": "ltex-{{version}}/bin/ltex.exe", "cli": "ltex-{{version}}/bin/ltex-cli.exe" } } ] },
          "bin": { "ltex": "{{source.asset.bin.lsp}}" } },
        { "name": "circleci", "description": "CircleCI.", "languages": ["YAML"], "categories": ["LSP"],
          "source": { "id": "pkg:github/CircleCI-Public/circleci@0.56.0", "asset": [
            { "target": "win_x64", "file": ["windows-amd64-lsp.exe", "schema.json"], "bin": "windows-amd64-lsp.exe" } ] },
          "bin": { "circleci": "{{source.asset.bin}}" } },
        { "name": "kotlin", "description": "Kotlin.", "languages": ["Kotlin"], "categories": ["LSP"],
          "source": { "id": "pkg:github/fwcd/kotlin@1.3.13", "asset": { "file": "server.zip", "target": "win", "bin": "server/bin/kotlin.bat" } },
          "bin": { "kotlin": "{{source.asset.bin}}" } },
        { "name": "wc", "description": "Web components.", "languages": ["HTML"], "categories": ["LSP"],
          "source": { "id": "pkg:github/wc/wc@%40wc%2Fserver%400.0.6", "asset": [ { "target": "win_x64", "file": "wc.exe" } ] },
          "bin": { "wc": "{{source.asset.file}}" } },
        { "name": "bsl", "description": "BSL.", "languages": ["BSL"], "categories": ["LSP"],
          "source": { "id": "pkg:github/1c/bsl@v1.0.7", "asset": { "file": "bsl-{{ version | strip_prefix \"v\" }}-exec.jar" } },
          "bin": { "bsl": "java-jar:{{source.asset.file}}" } },
        { "name": "phpactor", "description": "PHP.", "languages": ["PHP"], "categories": ["LSP"],
          "source": { "id": "pkg:github/phpactor/phpactor@2026.1", "asset": { "file": "phpactor.phar" } }, "bin": { "phpactor": "php:phpactor.phar" } },
        { "name": "gradle", "description": "Gradle.", "languages": ["Gradle"], "categories": ["LSP"],
          "source": { "id": "pkg:openvsx/vscjava/vscode-gradle@3.17.3", "download": { "file": "vscjava.vscode-gradle-{{version}}.vsix" } },
          "bin": { "gradle": "java-jar:extension/lib/gradle.jar" } },
        { "name": "terraform-ls", "description": "Terraform.", "languages": ["Terraform"], "categories": ["LSP"],
          "source": { "id": "pkg:generic/terraform-ls@v0.38.2", "download": [
            { "target": "linux_x64", "files": { "terraform-ls.zip": "https://releases.hashicorp.com/linux.zip" }, "bin": "terraform-ls" },
            { "target": "win_x64", "files": { "a-schema.json": "https://example.org/a.json",
              "terraform-ls.zip": "https://releases.hashicorp.com/{{ version | strip_prefix \"v\" }}/windows.zip" }, "bin": "terraform-ls.exe" } ] },
          "bin": { "terraform-ls": "{{source.download.bin}}" } },
        { "name": "csharp-ls", "description": "C#.", "languages": ["C#"], "categories": ["LSP"],
          "source": { "id": "pkg:nuget/csharp-ls@0.30.0" }, "bin": { "csharp-ls": "nuget:csharp-ls" } },
        { "name": "solargraph", "description": "Ruby.", "languages": ["Ruby"], "categories": ["LSP"],
          "source": { "id": "pkg:gem/solargraph@0.50.0", "extra_packages": ["solargraph-rails"] }, "bin": { "solargraph": "gem:solargraph" } },
        { "name": "sorbet", "description": "Ruby types.", "languages": ["Ruby"], "categories": ["LSP"],
          "source": { "id": "pkg:gem/sorbet@0.6", "supported_platforms": ["unix"] }, "bin": { "srb": "gem:srb" } },
        { "name": "coq-lsp", "description": "Coq.", "languages": ["Coq"], "categories": ["LSP"],
          "source": { "id": "pkg:opam/coq-lsp@0.1.8" }, "bin": { "coq-lsp": "opam:coq-lsp" } },
        { "name": "old-ls", "description": "Old.", "languages": ["Zig"], "categories": ["LSP"], "deprecation": { "message": "Use zls." },
          "source": { "id": "pkg:npm/old-ls@1.0.0" }, "bin": { "old-ls": "npm:old-ls" } },
        { "name": "linux-only", "description": "Linux.", "languages": ["Zig"], "categories": ["LSP"],
          "source": { "id": "pkg:github/x/y@1", "asset": [ { "target": "linux_x64", "file": "y" } ] }, "bin": { "linux-only": "y" } },
        { "name": "prettier", "description": "Formatter.", "languages": ["JavaScript"], "categories": ["Formatter"],
          "source": { "id": "pkg:npm/prettier@3.0.0" }, "bin": { "prettier": "npm:prettier" } }
    ]"#;

    fn plan_of(packages: &[Package], name: &str) -> Result<Plan, String> {
        packages.iter().find(|package| package.name == name).unwrap().plan.clone()
    }

    /// The files, what is stripped and what is renamed of a plan that
    /// downloads.
    fn files_of(plan: &Plan) -> (Vec<(&str, &str)>, &str, Option<&str>) {
        let Install::Files { files, strip, program, .. } = &plan.install else { panic!("{plan:?}") };
        (files.iter().map(|file| (file.url.as_str(), file.name.as_str())).collect(), strip, program.as_deref())
    }

    #[test]
    fn a_release_is_read_into_a_plan() {
        let packages = read(REGISTRY.as_bytes()).unwrap();
        assert_eq!(packages.len(), 26, "only language servers");
        let zls = plan_of(&packages, "zls").unwrap();
        let url = "https://github.com/zigtools/zls/releases/download/0.17.1/zls-x86_64-windows.zip";
        assert_eq!(files_of(&zls), (vec![(url, "zls-x86_64-windows.zip")], "", None));
        assert_eq!((&zls.launch, zls.home.as_str(), zls.source()), (&Launch::Program("zls".into()), "zls", "GitHub"));
        assert_eq!(zls.entries(), ["run:zls"]);
        let lua = plan_of(&packages, "lua-language-server").unwrap();
        assert_eq!((files_of(&lua).0[0].1, files_of(&lua).1), ("lua-language-server-3.19.4-win32-x64.zip", ""));
        assert_eq!(files_of(&plan_of(&packages, "clangd").unwrap()).1, "clangd_21.1.0");
        // A program named otherwise is named as it is run; one in a folder
        // of the archive has that folder unpacked.
        let helm = plan_of(&packages, "helm-ls").unwrap();
        assert_eq!((helm.launch.clone(), files_of(&helm).2), (Launch::Program("helm_ls".into()), Some("helm_ls_windows_amd64.exe")));
        let ltex = plan_of(&packages, "ltex").unwrap();
        assert_eq!((files_of(&ltex).1, files_of(&ltex).2), ("ltex-16.0.0", None));
        let circle = plan_of(&packages, "circleci").unwrap();
        assert_eq!(files_of(&circle).2, Some("windows-amd64-lsp.exe"));
        assert_eq!(files_of(&circle).0[1], ("https://github.com/CircleCI-Public/circleci/releases/download/0.56.0/schema.json", "schema.json"));
        // One that a batch file starts.
        let kotlin = plan_of(&packages, "kotlin").unwrap();
        assert_eq!((files_of(&kotlin).1, files_of(&kotlin).2, kotlin.home.as_str()), ("server", None, "kotlin"));
        // A version with characters a URL has its own use for.
        let wc = plan_of(&packages, "wc").unwrap();
        assert_eq!(files_of(&wc).0[0].0, "https://github.com/wc/wc/releases/download/@wc/server@0.0.6/wc.exe");
        // One file for every system.
        let bsl = plan_of(&packages, "bsl").unwrap();
        assert_eq!(bsl.launch, Launch::Interpreted { program: "java", before: vec!["-jar".into()], file: "bsl-1.0.7-exec.jar".into() });
        assert_eq!((bsl.home.as_str(), bsl.entries()), ("mason-bsl", vec!["run:java".to_owned()]));
        assert!(matches!(plan_of(&packages, "phpactor").unwrap().launch, Launch::Interpreted { program: "php", .. }));
    }

    #[test]
    fn other_sites_are_asked_for() {
        let packages = read(REGISTRY.as_bytes()).unwrap();
        let gradle = plan_of(&packages, "gradle").unwrap();
        assert_eq!(files_of(&gradle).0[0].0, "https://open-vsx.org/api/vscjava/vscode-gradle/3.17.3/file/vscjava.vscode-gradle-3.17.3.vsix");
        assert_eq!(gradle.entries(), ["run:java", "net:open-vsx.org", "net:openvsx.eclipsecontent.org"]);
        let terraform = plan_of(&packages, "terraform-ls").unwrap();
        assert_eq!(files_of(&terraform).0[0], ("https://releases.hashicorp.com/0.38.2/windows.zip", "terraform-ls.zip"), "the archive first");
        assert_eq!(terraform.entries(), ["run:terraform-ls", "net:releases.hashicorp.com", "net:example.org"]);
        assert_eq!(terraform.source(), "releases.hashicorp.com");
    }

    #[test]
    fn packages_are_read_into_plans() {
        let packages = read(REGISTRY.as_bytes()).unwrap();
        let yaml = plan_of(&packages, "yaml-language-server").unwrap();
        assert_eq!(yaml.install, Install::Npm { packages: vec!["yaml-language-server@2.0.0".into()] });
        assert_eq!(yaml.entries(), ["run:npm", "run:node"]);
        // The server, not the checker it is packed with.
        let pyright = plan_of(&packages, "pyright").unwrap();
        assert_eq!(pyright.launch, Launch::NpmBin { package: "pyright".into(), bin: "pyright-langserver".into() });
        let tsc = plan_of(&packages, "tsc").unwrap();
        assert_eq!(tsc.install, Install::Npm { packages: vec!["@typescript/native@7.0.0".into(), "typescript".into()] });
        let python = plan_of(&packages, "python-lsp-server").unwrap();
        assert_eq!((python.install, python.launch), (Install::Pypi { package: "python-lsp-server[all]==1.12.0".into() }, Launch::Program("pylsp".into())));
        assert_eq!(python.home, "pylsp");
        let go = plan_of(&packages, "gopls").unwrap();
        assert_eq!(go.install, Install::Golang { module: "golang.org/x/tools/gopls@v0.25.0".into() });
        assert_eq!(go.programs(), ["go", "gopls"]);
        assert_eq!(plan_of(&packages, "taplo").unwrap().install, Install::Cargo {
            name: "taplo-cli".into(),
            version: "0.9.3".into(),
            git: Some("https://github.com/tamasfe/taplo".into()),
            features: Some("lsp,cli".into())
        });
        let csharp = plan_of(&packages, "csharp-ls").unwrap();
        assert_eq!(csharp.install, Install::Nuget { package: "csharp-ls".into(), version: "0.30.0".into() });
        assert_eq!(csharp.programs(), ["dotnet", "csharp-ls"]);
        let ruby = plan_of(&packages, "solargraph").unwrap();
        assert_eq!(ruby.install, Install::Gem { packages: vec!["solargraph:0.50.0".into(), "solargraph-rails".into()] });
    }

    #[test]
    fn what_cannot_be_installed_says_why() {
        let packages = read(REGISTRY.as_bytes()).unwrap();
        for (name, why) in [
            ("zig-xz", "cannot be unpacked"),
            ("sorbet", "Does not run on Windows"),
            ("coq-lsp", "opam"),
            ("old-ls", "No longer kept up: Use zls."),
            ("linux-only", "Has no release for Windows"),
        ] {
            assert!(plan_of(&packages, name).is_err_and(|said| said.contains(why)), "{name}");
        }
    }

    #[test]
    fn the_server_is_told_from_a_packages_other_programs() {
        let known = |package: &str, lspconfig: Option<&str>, bins: &[&str]| {
            let bins: Vec<(String, String)> = bins.iter().map(|bin| ((*bin).to_owned(), String::new())).collect();
            server_of(package, lspconfig, &bins).map(|(bin, _)| bin.clone())
        };
        let server = |package: &str, bins: &[&str]| known(package, None, bins);
        assert_eq!(server("basedpyright", &["basedpyright", "basedpyright-langserver"]).as_deref(), Some("basedpyright-langserver"));
        assert_eq!(server("vectorcode", &["vectorcode", "vectorcode-mcp-server", "vectorcode-server"]).as_deref(), Some("vectorcode-server"));
        assert_eq!(server("tclint", &["tclfmt", "tclint", "tclsp"]).as_deref(), Some("tclsp"));
        assert_eq!(server("verible", &["verible-verilog-diff", "verible-verilog-ls"]).as_deref(), Some("verible-verilog-ls"));
        assert_eq!(server("jls", &["jls", "jls-debug-adapter"]).as_deref(), Some("jls"));
        assert_eq!(server("ruff", &["ruff"]).as_deref(), Some("ruff"));
        assert_eq!(known("slang", Some("slangd"), &["slangc", "slangd"]).as_deref(), Some("slangd"));
        let actions = ["actions-languageserver", "gh-actions-language-server"];
        assert_eq!(server("gh-actions-language-server", &actions).as_deref(), Some("gh-actions-language-server"));
        assert_eq!(server("none", &[]), None);
    }

    #[test]
    fn templates_are_filled_in() {
        let asset = serde_json::json!({ "file": "f-{{version}}.zip:libexec/", "ext": ".exe", "bin": { "lsp": "f/{{source.asset.file}}" } });
        assert_eq!(fill("a-{{version}}-b", "v1.2", &asset).as_deref(), Some("a-v1.2-b"));
        assert_eq!(fill(r#"x-{{ version | strip_prefix "v" }}.zip"#, "v1.2", &asset).as_deref(), Some("x-1.2.zip"));
        assert_eq!(fill("{{source.asset.file}}", "1", &asset).as_deref(), Some("f-1.zip"));
        assert_eq!(fill("sg{{source.asset.ext}}", "1", &asset).as_deref(), Some("sg.exe"));
        assert_eq!(fill("{{ source.asset.bin.lsp }}", "1", &asset).as_deref(), Some("f/f-1.zip"));
        assert_eq!(fill("{{ something.else }}", "", &asset), None);
        assert_eq!(fill("{{ source.asset.none }}", "", &asset), None);
        assert_eq!(program_name("OmniSharp.exe").as_deref(), Some("omnisharp"));
        assert_eq!(program_name("a b"), None);
        assert_eq!((decoded("%40a%2Fb%zz%"), encoded("a b/@c#")), ("@a/b%zz%".to_owned(), "a%20b/@c%23".to_owned()));
    }

    #[test]
    fn versions_are_shown_and_compared_by_their_numbers() {
        assert_eq!(shown_version("kotlin-lsp/v271.3588.0"), "271.3588.0");
        assert_eq!(shown_version("@wc-toolkit/language-server@0.0.6"), "0.0.6");
        assert_eq!(shown_version("lsp-v2.6.2"), "2.6.2");
        assert_eq!((shown_version("v0.5.5"), shown_version("2026-12-14"), shown_version("vnext")), ("0.5.5", "2026-12-14", "vnext"));
        assert!(is_newer("1.10.0", "1.9.3") && is_newer("v2.0", "1.9") && is_newer("2026-12-14", "2026-11-30") && is_newer("1.0.1", "1.0"));
        assert!(!is_newer("1.9.3", "1.10.0") && !is_newer("1.0", "1.0.0") && !is_newer("v1.2", "1.2"));
        assert!(is_newer("nightly", "stable") && !is_newer("nightly", "nightly"));
    }

    #[test]
    fn searching_finds_by_name_then_language() {
        let packages = read(REGISTRY.as_bytes()).unwrap();
        let names = |query: &str| search(&packages, query, 6).iter().map(|package| package.name.clone()).collect::<Vec<_>>();
        assert_eq!(names("zls"), ["zls"]);
        assert_eq!(names("go"), ["gopls"]);
        assert_eq!(names("Python"), ["pyright", "python-lsp-server"], "the usual one first");
        assert_eq!(names("py"), names("python"));
        assert_eq!(names("csharp"), ["csharp-ls"]);
        assert_eq!(names("lua"), ["lua-language-server"]);
        // What cannot be installed here comes last, to say why.
        assert_eq!(names("ruby"), ["solargraph", "sorbet"]);
        assert_eq!(names("zig")[0], "zls");
        assert_eq!(names("zig").len(), 4);
        assert!(names("").is_empty() && names("klingon").is_empty());
    }

    /// Run with the registry's JSON file in `MASON_REGISTRY`, and
    /// `--nocapture` to read each plan.
    #[test]
    #[ignore = "reads the registry itself"]
    fn the_registry_itself_is_read() {
        let file = std::env::var("MASON_REGISTRY").expect("MASON_REGISTRY");
        let packages = read(&std::fs::read(file).unwrap()).unwrap();
        for package in &packages {
            println!("{}\t{:?}\t{:?}", package.name, package.plan, package.lspconfig);
        }
        let plans = packages.iter().filter(|package| package.plan.is_ok()).count();
        assert!(plans * 10 > packages.len() * 7, "{plans} of {}", packages.len());
        for (name, program) in [("luau-lsp", "luau-lsp"), ("clangd", "clangd"), ("rust-analyzer", "rust-analyzer")] {
            let plan = plan_of(&packages, name).unwrap();
            assert_eq!((plan.home.as_str(), plan.launch), (program, Launch::Program(program.into())));
        }
    }

    #[test]
    fn what_the_registry_names_stays_in_its_folder() {
        for good in ["bin/x.exe", "libexec/main.lua", "node_modules/a/b.js"] {
            assert!(within(good), "{good}");
        }
        for bad in ["", "../x", "a/../../x", "/x", "\\x", "C:x", "C:\\x"] {
            assert!(!within(bad), "{bad}");
        }
        let plan = |home: &str, file: &str| Plan {
            install: Install::Npm { packages: Vec::new() },
            launch: Launch::Interpreted { program: "node", before: Vec::new(), file: file.into() },
            home: home.into(),
        };
        assert!(checked(plan("mason-x", "out/server.js")).is_ok());
        assert!(checked(plan("mason-x", "../../x.js")).is_err());
        assert!(checked(plan("../x", "server.js")).is_err());
        assert!(checked(plan("Mason-X", "server.js")).is_err());
        let downloaded = |url: &str, name: &str| Plan {
            install: Install::Files {
                from: "x".into(),
                files: vec![Download { url: url.into(), name: name.into() }],
                strip: String::new(),
                program: None,
            },
            ..plan("mason-x", "server.js")
        };
        assert!(checked(downloaded("https://x.org/a.zip", "a.zip")).is_ok());
        assert!(checked(downloaded("http://x.org/a.zip", "a.zip")).is_err());
        assert!(checked(downloaded("https://x.org/a.zip", "../a.zip")).is_err());
        assert!(checked(downloaded("https://x.org/a.zip", "b/a.zip")).is_err());
    }
}
