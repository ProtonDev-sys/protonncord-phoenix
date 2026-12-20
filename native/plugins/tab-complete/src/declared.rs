//! What the message's own code declares: functions with their parameters,
//! variables with a type where one is written or plain to see, and types.
//! Read line by line, as an editor without a language server would, so a
//! function written above is suggested with its arguments filled in.

use crate::{blocks::Language, words::Kind};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Declared {
    pub name: String,
    pub kind: Kind,
    /// Its parameters as written, for a function.
    pub parameters: Option<Vec<String>>,
    /// What it returns, or the variable's type, where known.
    pub returns: String,
    /// The table or class a function is declared on: `Module` in
    /// `function Module.load()`.
    pub object: Option<String>,
}

impl Declared {
    fn function(name: &str, parameters: Vec<String>, returns: &str, object: Option<&str>, method: bool) -> Self {
        Self {
            name: name.to_owned(),
            kind: if method { Kind::Method } else { Kind::Function },
            parameters: Some(parameters),
            returns: returns.trim().to_owned(),
            object: object.map(str::to_owned),
        }
    }

    fn named(name: &str, kind: Kind, returns: &str) -> Self {
        Self { name: name.to_owned(), kind, parameters: None, returns: returns.trim().to_owned(), object: None }
    }

    /// What the list shows beside it: `(a: number, b): string` for a
    /// function, the type for anything else.
    pub fn detail(&self) -> String {
        match &self.parameters {
            Some(parameters) if self.returns.is_empty() => format!("({})", parameters.join(", ")),
            Some(parameters) => format!("({}): {}", parameters.join(", "), self.returns),
            None => self.returns.clone(),
        }
    }
}

fn is_name(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// The name at the start of `text`, and what follows it.
fn name(text: &str) -> Option<(&str, &str)> {
    let text = text.trim_start();
    let end = text.find(|c: char| !is_name(c)).unwrap_or(text.len());
    (end > 0 && !text.starts_with(|c: char| c.is_ascii_digit())).then(|| (&text[..end], &text[end..]))
}

/// What is inside the brackets `text` starts with, and what follows them.
fn bracketed(text: &str, open: char, close: char) -> Option<(&str, &str)> {
    let text = text.trim_start();
    if !text.starts_with(open) {
        return None;
    }
    let mut depth = 0;
    for (at, c) in text.char_indices() {
        if c == open {
            depth += 1;
        } else if c == close {
            depth -= 1;
            if depth == 0 {
                return Some((&text[1..at], &text[at + 1..]));
            }
        }
    }
    None
}

/// Parameters split at the commas between them, not those inside
/// brackets of their types.
pub fn split_parameters(parameters: &str) -> Vec<String> {
    split(parameters)
}

fn split(parameters: &str) -> Vec<String> {
    let mut out = Vec::new();
    let (mut depth, mut start) = (0i32, 0);
    for (at, c) in parameters.char_indices() {
        match c {
            '(' | '[' | '{' | '<' => depth += 1,
            ')' | ']' | '}' | '>' => depth -= 1,
            ',' if depth == 0 => {
                out.push(parameters[start..at].trim().to_owned());
                start = at + 1;
            }
            _ => {}
        }
    }
    let last = parameters[start..].trim();
    if !last.is_empty() {
        out.push(last.to_owned());
    }
    out
}

/// What a Luau expression plainly is.
fn luau_type(expression: &str) -> String {
    let expression = expression.trim().trim_end_matches(';');
    let quoted = |text: &str| -> Option<String> {
        let text = text.trim_start();
        let quote = text.chars().next().filter(|c| *c == '"' || *c == '\'')?;
        let rest = &text[1..];
        Some(rest[..rest.find(quote)?].to_owned())
    };
    if expression.parse::<f64>().is_ok() || expression.starts_with("0x") {
        return "number".into();
    }
    if expression.starts_with(['"', '\'']) || expression.starts_with("[[") || expression.starts_with('`') {
        return "string".into();
    }
    if matches!(expression, "true" | "false") {
        return "boolean".into();
    }
    if expression.starts_with('{') {
        return "table".into();
    }
    if expression.starts_with("function") {
        return "function".into();
    }
    for call in ["Instance.new(", "GetService(", "WaitForChild(", "FindFirstChild("] {
        if let Some(at) = expression.find(call)
            && let Some(class) = quoted(&expression[at + call.len()..])
        {
            return if call.ends_with("Child(") { "Instance".into() } else { class };
        }
    }
    if expression.ends_with(".LocalPlayer") {
        return "Player".into();
    }
    if let Some((class, rest)) = name(expression)
        && rest.starts_with(".new(")
        && class.starts_with(char::is_uppercase)
    {
        return class.into();
    }
    if expression.starts_with("require(") {
        return "module".into();
    }
    match expression {
        "workspace" | "game.Workspace" => "Workspace".into(),
        "game" => "DataModel".into(),
        _ => String::new(),
    }
}

/// A plain expression's type in Python.
fn python_type(expression: &str) -> String {
    let expression = expression.trim();
    if expression.parse::<i64>().is_ok() {
        "int".into()
    } else if expression.parse::<f64>().is_ok() {
        "float".into()
    } else if expression.starts_with(['"', '\'']) || expression.starts_with("f\"") || expression.starts_with("f'") {
        "str".into()
    } else if matches!(expression, "True" | "False") {
        "bool".into()
    } else if expression.starts_with('[') {
        "list".into()
    } else if expression.starts_with('{') {
        "dict".into()
    } else if expression == "None" {
        "None".into()
    } else if let Some((class, rest)) = name(expression)
        && rest.starts_with('(')
        && class.starts_with(char::is_uppercase)
    {
        class.into()
    } else {
        String::new()
    }
}

/// A plain expression's type in JavaScript or TypeScript.
fn script_type(expression: &str) -> String {
    let expression = expression.trim().trim_end_matches(';');
    if expression.parse::<f64>().is_ok() {
        "number".into()
    } else if expression.starts_with(['"', '\'', '`']) {
        "string".into()
    } else if matches!(expression, "true" | "false") {
        "boolean".into()
    } else if expression.starts_with('[') {
        "array".into()
    } else if expression.starts_with('{') {
        "object".into()
    } else if let Some(rest) = expression.strip_prefix("new ")
        && let Some((class, _)) = name(rest)
    {
        class.into()
    } else {
        String::new()
    }
}

/// The name a C parameter or declaration gives: its last word.
fn c_name(declaration: &str) -> Option<&str> {
    let declaration = declaration.split('=').next()?.split('[').next()?.trim().trim_end_matches(|c: char| !is_name(c));
    let start = declaration.rfind(|c: char| !is_name(c)).map_or(0, |at| at + 1);
    let found = &declaration[start..];
    (!found.is_empty() && start > 0).then_some(found)
}

const C_TYPES: [&str; 22] = [
    "int", "char", "float", "double", "bool", "void", "long", "short", "unsigned", "signed", "auto", "size_t", "const", "static",
    "uint8_t", "uint16_t", "uint32_t", "uint64_t", "int32_t", "int64_t", "std", "string",
];

/// Everything `code` declares, in the order it is written, each name once.
pub fn declared(code: &str, language: Language) -> Vec<Declared> {
    let mut out: Vec<Declared> = Vec::new();
    for line in code.lines() {
        let line = line.trim();
        let found = match language {
            Language::Luau => luau(line),
            Language::Python => python(line),
            Language::JavaScript | Language::TypeScript => script(line),
            Language::Rust => rust(line),
            Language::C | Language::Cpp => c(line),
            Language::Other => Vec::new(),
        };
        for declared in found {
            if !out.iter().any(|other| other.name == declared.name && other.object == declared.object) {
                out.push(declared);
            }
        }
    }
    out
}

/// Parameters as variables, each with its written type.
fn parameters_of(parameters: &[String], separator: char) -> Vec<Declared> {
    parameters
        .iter()
        .filter_map(|parameter| {
            let (name, kind) = parameter.split_once(separator).map_or((parameter.as_str(), ""), |(name, kind)| (name, kind));
            let name = name.trim().trim_start_matches(['*', '&']).trim_start_matches("mut ").trim();
            (!name.is_empty() && name.chars().all(is_name) && !matches!(name, "self" | "cls"))
                .then(|| Declared::named(name, Kind::Variable, kind))
        })
        .collect()
}

fn luau(line: &str) -> Vec<Declared> {
    let mut out = Vec::new();
    let rest = line.strip_prefix("local ").unwrap_or(line).trim_start();
    let exported = line.strip_prefix("export ").unwrap_or(line);
    if let Some(rest) = rest.strip_prefix("function ") {
        // `function a.b:c(...)`: the last name is the function's.
        let path_end = rest.find('(').unwrap_or(rest.len());
        let path = rest[..path_end].trim();
        let (object, function, method) = match path.rfind(['.', ':']) {
            Some(at) => (Some(&path[..at]), &path[at + 1..], path[at..].starts_with(':')),
            None => (None, path, false),
        };
        if !function.is_empty()
            && function.chars().all(is_name)
            && let Some((parameters, after)) = bracketed(&rest[path_end..], '(', ')')
        {
            let parameters = split(parameters);
            let returns = after.trim().strip_prefix(':').unwrap_or("");
            out.extend(parameters_of(&parameters, ':'));
            out.push(Declared::function(function, parameters, returns, object, method));
        }
    } else if let Some(rest) = exported.strip_prefix("type ") {
        if let Some((name, _)) = name(rest) {
            out.push(Declared::named(name, Kind::Type, "type"));
        }
    } else if let Some(rest) = line.strip_prefix("local ") {
        let (names, value) = rest.split_once('=').map_or((rest, ""), |(names, value)| (names, value));
        let value = value.trim();
        let names: Vec<&str> = names.split(',').collect();
        for (at, declared) in names.iter().enumerate() {
            let (name, written) = declared.split_once(':').map_or((declared.trim(), ""), |(name, kind)| (name.trim(), kind.trim()));
            if name.is_empty() || !name.chars().all(is_name) {
                continue;
            }
            if at == 0
                && let Some(function) = value.strip_prefix("function")
                && let Some((parameters, after)) = bracketed(function, '(', ')')
            {
                let parameters = split(parameters);
                out.extend(parameters_of(&parameters, ':'));
                out.push(Declared::function(name, parameters, after.trim().strip_prefix(':').unwrap_or(""), None, false));
                continue;
            }
            let kind = if !written.is_empty() { written.to_owned() } else if names.len() == 1 { luau_type(value) } else { String::new() };
            out.push(Declared::named(name, Kind::Variable, &kind));
        }
    } else if let Some(rest) = line.strip_prefix("for ") {
        let names = rest.split([' ', '=']).take_while(|word| *word != "in" && !word.is_empty()).collect::<Vec<_>>().join(" ");
        for name in names.split(',').map(str::trim).filter(|name| !name.is_empty() && name.chars().all(is_name)) {
            out.push(Declared::named(name, Kind::Variable, ""));
        }
    }
    out
}

fn python(line: &str) -> Vec<Declared> {
    let mut out = Vec::new();
    let line = line.strip_prefix("async ").unwrap_or(line);
    if let Some(rest) = line.strip_prefix("def ") {
        if let Some((name, after)) = name(rest)
            && let Some((parameters, after)) = bracketed(after, '(', ')')
        {
            let mut parameters = split(parameters);
            let method = parameters.first().is_some_and(|first| matches!(first.as_str(), "self" | "cls"));
            parameters.retain(|parameter| !matches!(parameter.as_str(), "self" | "cls"));
            let returns = after.trim().strip_prefix("->").map_or("", |returns| returns.trim_end_matches(':').trim());
            out.extend(parameters_of(&parameters, ':'));
            out.push(Declared::function(name, parameters, returns, None, method));
        }
    } else if let Some(rest) = line.strip_prefix("class ") {
        if let Some((name, _)) = name(rest) {
            out.push(Declared::named(name, Kind::Type, "class"));
        }
    } else if let Some((target, value)) = line.split_once('=')
        && !value.starts_with('=')
        && !target.ends_with(['!', '<', '>', '+', '-', '*', '/'])
    {
        let (target, written) = target.split_once(':').map_or((target.trim(), ""), |(name, kind)| (name.trim(), kind.trim()));
        if !target.is_empty() && target.chars().all(is_name) {
            let kind = if written.is_empty() { python_type(value) } else { written.to_owned() };
            out.push(Declared::named(target, Kind::Variable, &kind));
        }
    }
    out
}

fn script(line: &str) -> Vec<Declared> {
    let mut out = Vec::new();
    let line = line.strip_prefix("export ").unwrap_or(line);
    let line = line.strip_prefix("default ").unwrap_or(line);
    let line = line.strip_prefix("async ").unwrap_or(line);
    if let Some(rest) = line.strip_prefix("function ") {
        let rest = rest.trim_start_matches('*');
        if let Some((name, after)) = name(rest)
            && let Some((parameters, after)) = bracketed(after.trim_start_matches(|c| c != '('), '(', ')')
        {
            let parameters = split(parameters);
            let returns = after.trim().strip_prefix(':').map_or("", |returns| returns.trim_end_matches('{').trim());
            out.extend(parameters_of(&parameters, ':'));
            out.push(Declared::function(name, parameters, returns, None, false));
        }
    } else if let Some(rest) = line.strip_prefix("class ").or_else(|| line.strip_prefix("interface ")) {
        if let Some((name, _)) = name(rest) {
            out.push(Declared::named(name, Kind::Type, if line.starts_with("class") { "class" } else { "interface" }));
        }
    } else if let Some(rest) = line.strip_prefix("type ") {
        if let Some((name, _)) = name(rest) {
            out.push(Declared::named(name, Kind::Type, "type"));
        }
    } else if let Some(rest) = ["const ", "let ", "var "].iter().find_map(|keyword| line.strip_prefix(keyword)) {
        let (target, value) = rest.split_once('=').map_or((rest, ""), |(target, value)| (target, value));
        let (target, written) = target.split_once(':').map_or((target.trim(), ""), |(name, kind)| (name.trim(), kind.trim()));
        if target.is_empty() || !target.chars().all(|c| is_name(c) || c == '$') {
            return out;
        }
        let value = value.trim();
        let value = value.strip_prefix("async ").unwrap_or(value);
        let arrow = bracketed(value, '(', ')').filter(|(_, after)| after.trim_start().starts_with("=>") || after.trim_start().starts_with(':'));
        let function = value.strip_prefix("function").and_then(|rest| bracketed(rest.trim_start_matches(|c| c != '('), '(', ')'));
        if let Some((parameters, _)) = arrow.or(function) {
            let parameters = split(parameters);
            out.extend(parameters_of(&parameters, ':'));
            out.push(Declared::function(target, parameters, "", None, false));
        } else {
            let kind = if written.is_empty() { script_type(value) } else { written.to_owned() };
            out.push(Declared::named(target, Kind::Variable, &kind));
        }
    }
    out
}

fn rust(line: &str) -> Vec<Declared> {
    let mut out = Vec::new();
    let mut line = line;
    for prefix in ["pub(crate) ", "pub ", "async ", "const ", "unsafe ", "extern \"C\" "] {
        line = line.strip_prefix(prefix).unwrap_or(line);
    }
    if let Some(rest) = line.strip_prefix("fn ") {
        if let Some((name, after)) = name(rest) {
            let after = if after.starts_with('<') { bracketed(after, '<', '>').map_or(after, |(_, rest)| rest) } else { after };
            if let Some((parameters, after)) = bracketed(after, '(', ')') {
                let all = split(parameters);
                let method = all.first().is_some_and(|first| first.contains("self"));
                let parameters: Vec<String> = all.into_iter().filter(|parameter| !parameter.contains("self")).collect();
                let returns = after.trim().strip_prefix("->").map_or("", |returns| returns.split(['{', ';']).next().unwrap_or("").split(" where").next().unwrap_or(""));
                out.extend(parameters_of(&parameters, ':'));
                out.push(Declared::function(name, parameters, returns, None, method));
            }
        }
    } else if let Some(rest) = ["struct ", "enum ", "trait ", "type "].iter().find_map(|keyword| line.strip_prefix(keyword)) {
        if let Some((name, _)) = name(rest) {
            out.push(Declared::named(name, Kind::Type, line.split(' ').next().unwrap_or("")));
        }
    } else if let Some(rest) = line.strip_prefix("let ") {
        let rest = rest.strip_prefix("mut ").unwrap_or(rest);
        let (target, value) = rest.split_once('=').map_or((rest, ""), |(target, value)| (target, value));
        let (target, written) = target.split_once(':').map_or((target.trim(), ""), |(name, kind)| (name.trim(), kind.trim()));
        if !target.is_empty() && target.chars().all(is_name) {
            let value = value.trim().trim_end_matches(';');
            let kind = if !written.is_empty() {
                written.to_owned()
            } else if value.starts_with('"') {
                "&str".into()
            } else if let Some((class, rest)) = name(value)
                && (rest.starts_with("::new(") || rest.starts_with(" {") || rest.starts_with('{'))
                && class.starts_with(char::is_uppercase)
            {
                class.into()
            } else {
                String::new()
            };
            out.push(Declared::named(target, Kind::Variable, &kind));
        }
    }
    out
}

fn c(line: &str) -> Vec<Declared> {
    let mut out = Vec::new();
    if let Some(rest) = line.strip_prefix("#define ") {
        if let Some((name, after)) = name(rest) {
            if let Some((parameters, _)) = bracketed(after, '(', ')').filter(|_| after.starts_with('(')) {
                out.push(Declared::function(name, split(parameters), "", None, false));
            } else {
                out.push(Declared::named(name, Kind::Constant, ""));
            }
        }
        return out;
    }
    if let Some(rest) = ["struct ", "class ", "enum ", "union "].iter().find_map(|keyword| line.strip_prefix(keyword)) {
        if let Some((name, _)) = name(rest.strip_prefix("class ").unwrap_or(rest)) {
            out.push(Declared::named(name, Kind::Type, line.split(' ').next().unwrap_or("")));
        }
        return out;
    }
    let first = line.split(|c: char| !is_name(c)).next().unwrap_or("");
    let typed = C_TYPES.contains(&first) || first.starts_with(char::is_uppercase) || line.starts_with("std::");
    if !typed || line.starts_with("return") {
        return out;
    }
    if let Some(open) = line.find('(')
        && !line[..open].contains(['=', '.'])
        && !line[..open].contains("->")
        && line[..open].trim().contains(' ')
    {
        // `int add(int a, int b) {`: a function.
        let head = line[..open].trim_end();
        if let Some(name) = c_name(head)
            && let Some((parameters, _)) = bracketed(&line[open..], '(', ')')
        {
            let returns = head[..head.len() - name.len()].trim();
            let parameters: Vec<String> = split(parameters).into_iter().filter(|parameter| parameter != "void").collect();
            for parameter in &parameters {
                if let Some(variable) = c_name(parameter) {
                    out.push(Declared::named(variable, Kind::Variable, parameter[..parameter.len() - variable.len()].trim()));
                }
            }
            out.push(Declared::function(name, parameters, returns, None, false));
        }
        return out;
    }
    // `int count = 0;`, `std::string name;`
    let declaration = line.trim_end_matches(';');
    let head = declaration.split('=').next().unwrap_or(declaration).trim_end();
    if let Some(name) = c_name(head) {
        out.push(Declared::named(name, Kind::Variable, head[..head.len() - name.len()].trim()));
    }
    out
}

/// What a C parameter list fills in: each parameter's name.
pub fn parameter_names(parameters: &[String], language: Language) -> Vec<String> {
    parameters
        .iter()
        .map(|parameter| match language {
            Language::C | Language::Cpp => c_name(parameter).unwrap_or(parameter).to_owned(),
            Language::Rust => parameter.split(':').next().unwrap_or(parameter).trim().trim_start_matches("mut ").to_owned(),
            _ => parameter.split([':', '=']).next().unwrap_or(parameter).trim().to_owned(),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn find<'a>(all: &'a [Declared], name: &str) -> &'a Declared {
        all.iter().find(|declared| declared.name == name).unwrap_or_else(|| panic!("{name} in {all:?}"))
    }

    #[test]
    fn luau_functions_and_variables() {
        let code = "local Players = game:GetService(\"Players\")\nlocal part = Instance.new(\"Part\")\nlocal count: number = 0\nlocal function test(a: number, b)\n    return true\nend\nfunction Module.load(name: string): boolean\nend\nlocal greet = function(who) end\nfor i, v in pairs(t) do";
        let all = declared(code, Language::Luau);
        assert_eq!(find(&all, "Players").returns, "Players");
        assert_eq!(find(&all, "part").returns, "Part");
        assert_eq!(find(&all, "count").returns, "number");
        let test = find(&all, "test");
        assert_eq!((test.kind, test.detail().as_str()), (Kind::Function, "(a: number, b)"));
        let load = find(&all, "load");
        assert_eq!((load.object.as_deref(), load.detail().as_str()), (Some("Module"), "(name: string): boolean"));
        assert_eq!(find(&all, "greet").parameters, Some(vec!["who".to_owned()]));
        assert_eq!(find(&all, "a").returns, "number");
        assert_eq!(find(&all, "v").kind, Kind::Variable);
    }

    #[test]
    fn other_languages() {
        let python = declared("def add(self, x: int, y=2) -> int:\nclass Point:\ncount = 0", Language::Python);
        assert_eq!(find(&python, "add").detail(), "(x: int, y=2): int");
        assert_eq!(find(&python, "Point").kind, Kind::Type);
        assert_eq!(find(&python, "count").returns, "int");
        let script = declared("const add = (a, b) => a + b;\nfunction greet(name: string): void {\nlet n = 1;", Language::TypeScript);
        assert_eq!(find(&script, "add").parameters, Some(vec!["a".to_owned(), "b".to_owned()]));
        assert_eq!(find(&script, "greet").detail(), "(name: string): void");
        assert_eq!(find(&script, "n").returns, "number");
        let rust = declared("pub fn area(&self, scale: f32) -> f32 {\nlet mut total: u32 = 0;", Language::Rust);
        assert_eq!((find(&rust, "area").kind, find(&rust, "area").detail().as_str()), (Kind::Method, "(scale: f32): f32"));
        assert_eq!(find(&rust, "total").returns, "u32");
        let c = declared("int add(int a, const char* b) {\nstd::string name = \"x\";\n#define MAX 10\nstruct Point {", Language::Cpp);
        let add = find(&c, "add");
        assert_eq!((add.returns.as_str(), add.parameters.clone()), ("int", Some(vec!["int a".to_owned(), "const char* b".to_owned()])));
        assert_eq!(parameter_names(add.parameters.as_ref().unwrap(), Language::Cpp), ["a", "b"]);
        assert_eq!(find(&c, "name").returns, "std::string");
        assert_eq!(find(&c, "MAX").kind, Kind::Constant);
        assert_eq!(find(&c, "Point").kind, Kind::Type);
    }
}
