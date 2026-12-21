//! Mason's registry of language servers (github.com/mason-org/mason-registry),
//! which Neovim's users install their servers from: each server's name,
//! languages and where it comes from. Searched here, and read into a plan
//! to install one on Windows and start it: a release's file from GitHub, a
//! package from npm, PyPI or crates.io, or a Go module.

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

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Install {
    /// A release's file, by its URL and name; the folder of what it holds
    /// that is the server's, which is unpacked as its own; where its
    /// program is then, to be named as it is run; and files it needs with
    /// it, by URL and name.
    Github { url: String, file: String, strip: String, program: Option<String>, more: Vec<(String, String)> },
    /// npm packages, the server's first.
    Npm { packages: Vec<String> },
    /// A Python package, in an environment of its own.
    Pypi { package: String },
    /// A crate, built by cargo, from its repository when it has one there,
    /// with the features it needs.
    Cargo { name: String, version: String, git: Option<String>, features: Option<String> },
    /// A Go module, built by `go install`.
    Golang { module: String },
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

/// `plan`, when every name the registry gave it stays in its folder.
fn checked(plan: Plan) -> Result<Plan, String> {
    let mut paths: Vec<&str> = Vec::new();
    if let Install::Github { program, more, .. } = &plan.install {
        paths.extend(program.as_deref());
        paths.extend(more.iter().map(|(_, name)| name.as_str()));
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

impl Plan {
    /// The programs it runs, to install it and to start it, each once.
    pub fn programs(&self) -> Vec<String> {
        let mut programs: Vec<String> = match &self.install {
            Install::Github { .. } => Vec::new(),
            Install::Npm { .. } => vec!["npm".into()],
            Install::Pypi { .. } => vec!["python".into()],
            Install::Cargo { .. } => vec!["cargo".into()],
            Install::Golang { .. } => vec!["go".into()],
        };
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

    /// Where it comes from, in a few words.
    pub fn source(&self) -> &'static str {
        match self.install {
            Install::Github { .. } => "GitHub release",
            Install::Npm { .. } => "npm",
            Install::Pypi { .. } => "PyPI",
            Install::Cargo { .. } => "crates.io",
            Install::Golang { .. } => "Go",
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
            let path = name.strip_prefix("source.asset.")?;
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

/// Whether a target is 64-bit Windows.
fn windows(target: &Value) -> bool {
    let fits = |target: &str| matches!(target, "win" | "win_x64");
    match target {
        Value::String(target) => fits(target),
        Value::Array(targets) => targets.iter().filter_map(Value::as_str).any(fits),
        _ => false,
    }
}

/// `pkg:type/namespace/name@version`, and what follows `?` or `#`.
fn purl(id: &str) -> Option<(&str, &str, &str)> {
    let rest = id.strip_prefix("pkg:")?;
    let (kind, rest) = rest.split_once('/')?;
    let rest = rest.split(['?', '#']).next()?;
    let (name, version) = rest.rsplit_once('@')?;
    Some((kind, name, version))
}

fn decoded(name: &str) -> String {
    name.replace("%40", "@").replace("%2F", "/").replace("%2f", "/")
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

/// The plan for one package, or why there is none on Windows.
fn plan(package: &Value, version: &str, bin_name: &str, bin: &str) -> Result<Plan, String> {
    let source = &package["source"];
    let id = source["id"].as_str().unwrap_or("");
    let (kind, name, _) = purl(id).ok_or_else(|| format!("{id} is not a package this can read"))?;
    let (how, path) = bin.split_once(':').filter(|(how, _)| !how.contains('{')).unwrap_or(("", bin));
    let own = || program_name(bin_name).ok_or_else(|| format!("{bin_name} is not a name it can be run by"));
    match kind {
        "github" => {
            let assets = match &source["asset"] {
                Value::Array(assets) => assets.clone(),
                Value::Object(_) => vec![source["asset"].clone()],
                _ => return Err("it has no release file".into()),
            };
            let asset = assets.iter().find(|asset| windows(&asset["target"])).ok_or("it has no release file for Windows")?;
            // Its file, and any it needs with it, which are downloaded as
            // they are.
            let (file, more) = match &asset["file"] {
                Value::String(file) => (file.as_str(), Vec::new()),
                Value::Array(files) => {
                    let mut files = files.iter().filter_map(Value::as_str);
                    (files.next().ok_or("its release has no file")?, files.collect())
                }
                _ => return Err("its release has no file".into()),
            };
            let file = fill(file, version, asset).ok_or("its file's name could not be worked out")?;
            // `file:folder/` puts it in a folder; it is unpacked at the top here.
            let (file, folder) = file.split_once(':').unwrap_or((&file, ""));
            let lower = file.to_ascii_lowercase();
            if !matches!(lower.rsplit('.').next(), Some("zip" | "vsix" | "gz" | "tgz" | "exe")) {
                return Err(format!("its release is {file}, which this cannot unpack"));
            }
            let download = |file: &str| format!("https://github.com/{name}/releases/download/{version}/{file}");
            let more = more
                .into_iter()
                .map(|other| {
                    let other = fill(other, version, asset).ok_or("its files' names could not be worked out")?;
                    let other = other.split(':').next().unwrap_or("").to_owned();
                    if other.is_empty() || other.contains(['/', '\\']) || other.starts_with('.') {
                        return Err(format!("its file {other} has no place here"));
                    }
                    Ok((download(&other), other))
                })
                .collect::<Result<Vec<_>, String>>()?;
            // Filled in, the program may say how it is run, as `exec:` does.
            let bin = fill(bin, version, asset).ok_or("its program's name could not be worked out")?;
            let (how, path) = bin.split_once(':').filter(|(how, _)| !how.contains(['/', '.'])).unwrap_or(("", &bin));
            let path = path.strip_prefix(folder).unwrap_or(path).trim_start_matches(['/', '.']).to_owned();
            let url = download(file);
            let launch = match how {
                "" | "exec" => {
                    let program = own()?;
                    let file_name = path.rsplit('/').next().unwrap_or(&path);
                    if !file_name.to_ascii_lowercase().ends_with(".exe") {
                        return Err(format!("its program is {file_name}, which is not one the host runs"));
                    }
                    // The host finds it at the top of its folder or in `bin`:
                    // the folder it is in, or the one above its `bin`, is
                    // unpacked as the server's own, and the program is named
                    // as it is run.
                    let at = path.strip_suffix(file_name).unwrap_or("").trim_end_matches('/');
                    let (strip, inside) = match at.strip_suffix("/bin") {
                        _ if at == "bin" => ("", "bin/"),
                        Some(above) => (above, "bin/"),
                        None => (at, ""),
                    };
                    let renamed = (program_name(file_name).as_deref() != Some(program.as_str())).then(|| format!("{inside}{file_name}"));
                    let install = Install::Github { url, file: file.to_owned(), strip: strip.to_owned(), program: renamed, more };
                    return Ok(Plan { install, launch: Launch::Program(program.clone()), home: program });
                }
                "node" => Launch::Interpreted { program: "node", before: Vec::new(), file: path },
                "java-jar" => Launch::Interpreted { program: "java", before: vec!["-jar".into()], file: path },
                "dotnet" => Launch::Interpreted { program: "dotnet", before: Vec::new(), file: path },
                "python" => Launch::Interpreted { program: "python", before: Vec::new(), file: path },
                other => return Err(format!("it runs with {other}, which this cannot start")),
            };
            let install = Install::Github { url, file: file.to_owned(), strip: String::new(), program: None, more };
            Ok(Plan { install, launch, home: format!("mason-{}", package["name"].as_str().unwrap_or(name)) })
        }
        "npm" => {
            let mut packages = vec![format!("{}@{version}", decoded(name))];
            packages.extend(source["extra_packages"].as_array().into_iter().flatten().filter_map(Value::as_str).map(str::to_owned));
            let bin = if how == "npm" { path.to_owned() } else { bin_name.to_owned() };
            Ok(Plan {
                install: Install::Npm { packages },
                launch: Launch::NpmBin { package: decoded(name), bin },
                home: format!("mason-{}", package["name"].as_str().unwrap_or(name)),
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
                    .map(|value| value.replace("%3A", ":").replace("%2F", "/").replace("%2C", ","))
            };
            Ok(Plan {
                install: Install::Cargo { name: decoded(name), version: version.to_owned(), git: query("repository_url"), features: query("features") },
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
        other => Err(format!("it comes from {other}, which this cannot install from")),
    }
}

/// The language servers of the registry, as JSON.
pub fn read(json: &[u8]) -> Result<Vec<Package>, String> {
    let all: Vec<Value> = serde_json::from_slice(json).map_err(|_| "the registry is not JSON".to_owned())?;
    Ok(all
        .iter()
        .filter(|package| package["categories"].as_array().is_some_and(|categories| categories.iter().any(|category| category == "LSP")))
        .filter_map(|package| {
            let name = package["name"].as_str()?.to_owned();
            let version = purl(package["source"]["id"].as_str()?)?.2.to_owned();
            let lspconfig = package["neovim"]["lspconfig"].as_str().map(str::to_owned);
            let bins: Vec<(String, String)> = package["bin"]
                .as_object()
                .map(|bins| bins.iter().filter_map(|(name, how)| Some((name.clone(), how.as_str()?.to_owned()))).collect())
                .unwrap_or_default();
            // The program that is the server: the one named like the
            // package, or else the first.
            let main = bins.iter().find(|(bin, _)| *bin == name).or_else(|| bins.first());
            let plan = match main {
                Some((bin_name, bin)) => plan(package, &version, bin_name, bin).and_then(checked),
                None => Err("it names no program to run".into()),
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

/// The servers that fit `query` best, that can be installed here, best
/// first: by name, then language, then description.
pub fn search<'a>(packages: &'a [Package], query: &str, most: usize) -> Vec<&'a Package> {
    let query = query.trim().to_lowercase();
    if query.is_empty() {
        return Vec::new();
    }
    let score = |package: &Package| -> Option<u8> {
        let name = package.name.to_lowercase();
        let languages: Vec<String> = package.languages.iter().map(|language| language.to_lowercase()).collect();
        Some(if name == query {
            0
        } else if languages.contains(&query) {
            1
        } else if name.starts_with(&query) {
            2
        } else if name.contains(&query) {
            3
        } else if languages.iter().any(|language| language.starts_with(&query)) {
            4
        } else if query.len() >= 3 && package.description.to_lowercase().contains(&query) {
            5
        } else {
            return None;
        })
    };
    let mut found: Vec<(u8, &Package)> =
        packages.iter().filter(|package| package.plan.is_ok()).filter_map(|package| Some((score(package)?, package))).collect();
    // Among as good, one named for what was asked, then one for fewer
    // languages (a server for it, not a spelling checker for all), then
    // by name.
    let rank = |package: &Package| (!package.name.to_lowercase().contains(&query), package.languages.len());
    found.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| rank(a.1).cmp(&rank(b.1))).then_with(|| a.1.name.cmp(&b.1.name)));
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
        { "name": "typescript-language-server", "description": "TypeScript & JavaScript Language Server.", "languages": ["TypeScript", "JavaScript"], "categories": ["LSP"],
          "source": { "id": "pkg:npm/typescript-language-server@4.3.3", "extra_packages": ["typescript"] },
          "bin": { "typescript-language-server": "npm:typescript-language-server" } },
        { "name": "python-lsp-server", "description": "Fork of the python-language-server project.", "languages": ["Python"], "categories": ["LSP"],
          "source": { "id": "pkg:pypi/python-lsp-server@1.12.0", "extra": "all" }, "bin": { "pylsp": "pypi:pylsp" } },
        { "name": "gopls", "description": "gopls is the official language server for Go.", "languages": ["Go"], "categories": ["LSP"],
          "source": { "id": "pkg:golang/golang.org/x/tools/gopls@v0.25.0" }, "bin": { "gopls": "golang:gopls" } },
        { "name": "taplo", "description": "A TOML toolkit.", "languages": ["TOML"], "categories": ["LSP"],
          "source": { "id": "pkg:cargo/taplo-cli@0.9.3?features=lsp" }, "bin": { "taplo": "cargo:taplo" } },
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
        { "name": "solargraph", "description": "Ruby.", "languages": ["Ruby"], "categories": ["LSP"],
          "source": { "id": "pkg:gem/solargraph@0.50.0" }, "bin": { "solargraph": "gem:solargraph" } },
        { "name": "prettier", "description": "Formatter.", "languages": ["JavaScript"], "categories": ["Formatter"],
          "source": { "id": "pkg:npm/prettier@3.0.0" }, "bin": { "prettier": "npm:prettier" } }
    ]"#;

    fn find<'a>(packages: &'a [Package], name: &str) -> &'a Package {
        packages.iter().find(|package| package.name == name).unwrap()
    }

    #[test]
    fn the_registry_is_read_into_plans() {
        let packages = read(REGISTRY.as_bytes()).unwrap();
        assert_eq!(packages.len(), 15, "only language servers");
        let zls = find(&packages, "zls").plan.clone().unwrap();
        assert_eq!(zls.install, Install::Github {
            url: "https://github.com/zigtools/zls/releases/download/0.17.1/zls-x86_64-windows.zip".into(),
            file: "zls-x86_64-windows.zip".into(),
            strip: String::new(),
            program: None,
            more: Vec::new(),
        });
        assert_eq!((zls.launch, zls.home.as_str()), (Launch::Program("zls".into()), "zls"));
        let lua = find(&packages, "lua-language-server").plan.clone().unwrap();
        assert!(matches!(&lua.install, Install::Github { file, strip, .. } if file == "lua-language-server-3.19.4-win32-x64.zip" && strip.is_empty()));
        let clangd = find(&packages, "clangd").plan.clone().unwrap();
        assert!(matches!(&clangd.install, Install::Github { strip, .. } if strip == "clangd_21.1.0"));
        assert!(find(&packages, "zig-xz").plan.as_ref().is_err_and(|why| why.contains("cannot unpack")));
        // A program named otherwise is named as it is run; one in a folder
        // of the archive has that folder unpacked.
        let helm = find(&packages, "helm-ls").plan.clone().unwrap();
        assert_eq!(helm.launch, Launch::Program("helm_ls".into()));
        assert!(matches!(&helm.install, Install::Github { program: Some(program), .. } if program == "helm_ls_windows_amd64.exe"));
        let ltex = find(&packages, "ltex").plan.clone().unwrap();
        assert!(matches!(&ltex.install, Install::Github { strip, program: None, .. } if strip == "ltex-16.0.0"));
        let circle = find(&packages, "circleci").plan.clone().unwrap();
        assert!(matches!(&circle.install, Install::Github { program: Some(program), more, .. }
            if program == "windows-amd64-lsp.exe" && more[0].1 == "schema.json" && more[0].0.ends_with("/0.56.0/schema.json")));
        assert!(find(&packages, "kotlin").plan.as_ref().is_err_and(|why| why.contains("not one the host runs")));
        assert_eq!(lua.launch, Launch::Program("lua-language-server".into()));
        assert_eq!(find(&packages, "lua-language-server").lspconfig.as_deref(), Some("lua_ls"));
        assert_eq!(find(&packages, "marksman").plan.clone().unwrap().launch, Launch::Program("marksman".into()));
        let yaml = find(&packages, "yaml-language-server").plan.clone().unwrap();
        assert_eq!(yaml.install, Install::Npm { packages: vec!["yaml-language-server@2.0.0".into()] });
        assert_eq!(yaml.programs(), ["npm", "node"]);
        let typescript = find(&packages, "typescript-language-server").plan.clone().unwrap();
        assert_eq!(typescript.install, Install::Npm { packages: vec!["typescript-language-server@4.3.3".into(), "typescript".into()] });
        let python = find(&packages, "python-lsp-server").plan.clone().unwrap();
        assert_eq!((python.install, python.launch), (Install::Pypi { package: "python-lsp-server[all]==1.12.0".into() }, Launch::Program("pylsp".into())));
        assert_eq!(python.home, "pylsp");
        let go = find(&packages, "gopls").plan.clone().unwrap();
        assert_eq!(go.install, Install::Golang { module: "golang.org/x/tools/gopls@v0.25.0".into() });
        assert_eq!(go.programs(), ["go", "gopls"]);
        assert_eq!(find(&packages, "taplo").plan.clone().unwrap().install, Install::Cargo {
            name: "taplo-cli".into(),
            version: "0.9.3".into(),
            git: None,
            features: Some("lsp".into())
        });
        assert!(find(&packages, "solargraph").plan.is_err());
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
    }

    #[test]
    fn searching_finds_by_name_then_language() {
        let packages = read(REGISTRY.as_bytes()).unwrap();
        let names = |query: &str| search(&packages, query, 6).iter().map(|package| package.name.clone()).collect::<Vec<_>>();
        assert_eq!(names("zls"), ["zls"]);
        assert_eq!(names("go"), ["gopls"]);
        assert_eq!(names("Python"), ["python-lsp-server"]);
        assert_eq!(names("lua"), ["lua-language-server"]);
        assert_eq!(names("script"), ["typescript-language-server"]);
        assert!(names("ruby").is_empty(), "what cannot be installed here is left out");
        assert!(names("").is_empty());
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
    }
}
