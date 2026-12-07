//! Guessing a code block's language from its text: each language has
//! patterns typical of it, with weights, and the one scoring most wins if
//! it scores enough and more than any other.

use protonncord_plugin_kit::serde_json;
use regex::{Regex, RegexBuilder};
use std::sync::LazyLock;

/// The least score a guess needs.
const ENOUGH: u32 = 3;

/// Each language, as Phoenix names it, with its patterns and their weights.
const RULES: &[(&str, &[(&str, u32)])] = &[
    ("rust", &[
        (r"\bfn\s+\w+\s*(<[^>]*>)?\s*\(", 3),
        (r"\blet\s+mut\b", 3),
        (r"\bimpl\b", 2),
        (r"\bpub\s+(fn|struct|enum|mod|trait)\b", 3),
        (r"\b(println|format|vec|eprintln)!\(", 3),
        (r"(?m)^\s*use\s+\w+::", 3),
        (r"&mut\s", 2),
        (r"#\[derive", 3),
        (r"\b(Option|Result|Some|None|Ok|Err)\b", 1),
    ]),
    ("python", &[
        (r"(?m)^\s*def\s+\w+\s*\(.*\)\s*(->\s*[\w\[\], .]+)?:", 3),
        (r"(?m)^\s*import\s+\w+(\s+as\s+\w+)?\s*$", 2),
        (r"(?m)^\s*from\s+[\w.]+\s+import\b", 3),
        (r"(?m)^\s*(if|elif|for|while|with|class|try|except)\b.*:\s*$", 2),
        (r"\belif\b", 3),
        (r"\bprint\(", 1),
        (r"\b(None|True|False)\b", 1),
        (r"__\w+__", 2),
        (r"\bself\.", 1),
    ]),
    ("javascript", &[
        (r"\b(const|let|var)\s+\w+\s*=", 2),
        (r"=>", 1),
        (r"\bfunction\s*\w*\s*\(", 2),
        (r"\bconsole\.(log|error|warn)\(", 3),
        (r"\brequire\(['\x22]", 2),
        (r"\b(document|window)\.", 2),
        (r"===|!==", 2),
        (r"\bexport\s+(default|const|function|class)\b", 2),
        (r"\bimport\s+.*\s+from\s+['\x22]", 2),
        (r"\b(undefined|null)\b", 1),
    ]),
    ("css", &[
        (r"(?m)^\s*[.#]?[\w-]+([\s,>+~:]+[.#]?[\w-]+)*\s*\{", 1),
        (r"(?m)^\s*[\w-]+\s*:\s*[^;{}]+;", 1),
        (r"\b(color|margin|padding|display|font-size|background(-color)?|border|width|height)\s*:", 3),
        (r"@media\b|@import\b|@keyframes\b", 3),
        (r"\b\d+(px|em|rem|vh|vw)\b", 1),
    ]),
    ("html", &[
        (r"(?i)<(!doctype|html|div|span|p|a|head|body|script|ul|li|table|img|br)\b", 3),
        (r"</\w+>", 2),
    ]),
    ("c", &[
        (r"#include\s*<\w+\.h>", 4),
        (r"\bprintf\(", 2),
        (r"\bint\s+main\s*\(", 2),
        (r"\b(malloc|free|sizeof)\(", 2),
        (r"\bstruct\s+\w+\s*\{", 1),
    ]),
    ("cpp", &[
        (r"#include\s*<\w+>", 4),
        (r"\bstd::", 3),
        (r"\b(cout|cin|endl)\b", 3),
        (r"\btemplate\s*<", 3),
        (r"\bnamespace\s+\w+", 1),
        (r"\bint\s+main\s*\(", 1),
    ]),
    ("csharp", &[
        (r"\busing\s+System", 4),
        (r"\bConsole\.Write", 3),
        (r"\{\s*get;\s*(set;)?\s*\}", 3),
        (r"\b(public|private|internal)\s+(static\s+)?(void|string|int|bool|async)\s+\w+\s*\(", 1),
        (r"\bvar\s+\w+\s*=", 1),
        (r"\bstring\s+\w+", 1),
    ]),
    ("java", &[
        (r"\bSystem\.out\.print", 4),
        (r"\bpublic\s+static\s+void\s+main", 3),
        (r"\bimport\s+java\.", 4),
        (r"@Override", 3),
        (r"\bString\s+\w+", 1),
        (r"\b(extends|implements)\b", 1),
    ]),
    ("go", &[
        (r"(?m)^\s*package\s+\w+\s*$", 3),
        (r"\bfunc\s+(\(\w+\s+\*?\w+\)\s*)?\w+\s*\(", 3),
        (r":=", 2),
        (r"\bfmt\.", 3),
        (r"\bimport\s*\(", 2),
        (r"\b(go\s+func|chan|defer)\b", 2),
    ]),
    ("bash", &[
        (r"(?m)^#!/(usr/)?bin/(env\s+)?(ba|z)?sh", 5),
        (r"(?m)^\s*(\$\s+)?(echo|cd|ls|export|sudo|apt|apt-get|npm|pip|git|curl|wget|mkdir|rm|chmod|cargo)\s", 2),
        (r"\$\{?\w+\}?", 1),
        (r"(?m)^\s*(fi|done|esac)\s*$", 3),
        (r"(?m)^\s*\$\s", 2),
    ]),
    ("sql", &[
        (r"(?is)\bSELECT\b.+\bFROM\b", 4),
        (r"(?i)\b(INSERT\s+INTO|UPDATE\s+\w+\s+SET|DELETE\s+FROM|CREATE\s+TABLE|ALTER\s+TABLE)\b", 4),
        (r"(?i)\bWHERE\b", 1),
        (r"(?i)\b(INNER|LEFT|RIGHT)?\s*JOIN\b", 1),
    ]),
    ("lua", &[
        (r"\blocal\s+\w+\s*=", 2),
        (r"\blocal\s+function\b", 3),
        (r"\bthen\b", 2),
        (r"\bnil\b", 2),
        (r"\b(i?pairs)\(", 3),
        (r"\bgame:GetService\(", 4),
        (r"~=", 2),
        (r"(?m)^\s*end\s*$", 1),
    ]),
    ("yaml", &[
        (r"(?m)^---\s*$", 2),
        (r"(?m)^\s*-\s+[\w\x22']", 1),
    ]),
    ("php", &[(r"<\?php", 5), (r"\$\w+\s*=", 1), (r"\bfunction\s+\w+\s*\(\s*\$", 3), (r"\becho\b", 1)]),
    ("ruby", &[
        (r"(?m)^\s*def\s+\w+[?!]?\s*(\(.*\))?\s*$", 2),
        (r"(?m)^\s*end\s*$", 1),
        (r"\bputs\b", 3),
        (r"\brequire\s+['\x22]", 2),
        (r"\bdo\s*\|\w+(,\s*\w+)*\|", 3),
        (r"\battr_(accessor|reader|writer)\b", 3),
    ]),
];

/// Patterns of TypeScript, scored on top of JavaScript's.
const TYPESCRIPT: &[(&str, u32)] = &[
    (r":\s*(string|number|boolean|any|void|unknown|never)\b", 3),
    (r"\binterface\s+\w+\s*\{", 2),
    (r"\btype\s+\w+\s*=", 2),
    (r"\bas\s+(string|number|any|const)\b", 2),
];

type Compiled = Vec<(&'static str, Vec<(Regex, u32)>)>;

fn compile_ascii(pattern: &str) -> Option<Regex> {
    RegexBuilder::new(pattern)
        .unicode(false)
        .dfa_size_limit(4 * 1024)
        .build()
        .or_else(|_| {
            RegexBuilder::new(pattern)
                .dfa_size_limit(4 * 1024)
                .build()
        })
        .ok()
}

fn compile(rules: &[(&str, u32)]) -> Vec<(Regex, u32)> {
    rules
        .iter()
        .filter_map(|&(pattern, weight)| Some((compile_ascii(pattern)?, weight)))
        .collect()
}

static COMPILED: LazyLock<Compiled> = LazyLock::new(|| RULES.iter().map(|&(name, rules)| (name, compile(rules))).collect());
static COMPILED_TYPESCRIPT: LazyLock<Vec<(Regex, u32)>> = LazyLock::new(|| compile(TYPESCRIPT));

fn score(rules: &[(Regex, u32)], code: &str) -> u32 {
    rules.iter().filter(|(regex, _)| regex.is_match(code)).map(|(_, weight)| weight).sum()
}

/// Whether every line of `code` that is not blank or a comment reads as
/// YAML: `key: value`, `- item` or `key:`.
fn looks_like_yaml(code: &str) -> bool {
    static LINE: LazyLock<Option<Regex>> =
        LazyLock::new(|| compile_ascii(r#"^\s*(-\s+)?([\w"'.-]+:(\s+[^{};]*)?|-\s+[^{};]+|---)\s*$"#));
    let Some(line) = LINE.as_ref() else { return false };
    let lines: Vec<&str> = code.lines().filter(|text| !text.trim().is_empty() && !text.trim_start().starts_with('#')).collect();
    lines.len() >= 2 && lines.iter().all(|text| line.is_match(text))
}

/// The language `code` is most likely written in, as Phoenix names it, or
/// `None` when no guess is good enough.
pub fn language(code: &str) -> Option<&'static str> {
    let trimmed = code.trim();
    if trimmed.is_empty() {
        return None;
    }
    if (trimmed.starts_with('{') || trimmed.starts_with('['))
        && serde_json::from_str::<serde_json::Value>(trimmed).is_ok_and(|value| value.is_object() || value.is_array())
    {
        return Some("json");
    }
    let mut scores: Vec<(&str, u32)> = COMPILED.iter().map(|(name, rules)| (*name, score(rules, code))).collect();
    if looks_like_yaml(code)
        && let Some(yaml) = scores.iter_mut().find(|(name, _)| *name == "yaml")
    {
        yaml.1 += 4;
    }
    let typescript = score(&COMPILED_TYPESCRIPT, code);
    if typescript > 0
        && let Some(&(_, javascript)) = scores.iter().find(|(name, _)| *name == "javascript")
    {
        scores.push(("typescript", javascript + typescript));
    }
    scores.sort_by_key(|&(_, score)| std::cmp::Reverse(score));
    match scores.as_slice() {
        [(name, best), (_, next), ..] if *best >= ENOUGH && best > next => Some(name),
        [(name, best)] if *best >= ENOUGH => Some(name),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::language;

    #[test]
    fn every_pattern_compiles() {
        let rules: usize = super::RULES.iter().map(|(_, rules)| rules.len()).sum();
        let compiled: usize = super::COMPILED.iter().map(|(_, rules)| rules.len()).sum();
        assert_eq!(rules, compiled);
        assert_eq!(super::COMPILED_TYPESCRIPT.len(), super::TYPESCRIPT.len());
    }

    #[test]
    fn common_languages_are_told_apart() {
        let cases = [
            ("rust", "fn main() {\n    let mut x = 1;\n    println!(\"{x}\");\n}"),
            ("python", "def add(a, b):\n    return a + b\n\nif __name__ == \"__main__\":\n    print(add(1, 2))"),
            ("javascript", "const add = (a, b) => a + b;\nconsole.log(add(1, 2));"),
            ("typescript", "const add = (a: number, b: number): number => a + b;\nconsole.log(add(1, 2));"),
            ("json", "{\"name\": \"x\", \"list\": [1, 2]}"),
            ("html", "<div class=\"box\">\n  <p>Hello</p>\n</div>"),
            ("css", ".box {\n  color: red;\n  margin: 4px;\n}"),
            ("c", "#include <stdio.h>\nint main(void) {\n    printf(\"hi\\n\");\n}"),
            ("cpp", "#include <iostream>\nint main() {\n    std::cout << \"hi\" << std::endl;\n}"),
            ("csharp", "using System;\nclass A {\n    static void Main() { Console.WriteLine(\"hi\"); }\n}"),
            ("java", "public class A {\n    public static void main(String[] args) {\n        System.out.println(\"hi\");\n    }\n}"),
            ("go", "package main\n\nimport \"fmt\"\n\nfunc main() {\n    x := 1\n    fmt.Println(x)\n}"),
            ("bash", "#!/bin/bash\nfor f in *.txt; do\n  echo \"$f\"\ndone"),
            ("sql", "SELECT name, age FROM users WHERE age > 30 ORDER BY name;"),
            ("lua", "local Players = game:GetService(\"Players\")\nfor _, p in ipairs(Players:GetPlayers()) do\n  print(p.Name)\nend"),
            ("yaml", "name: build\non: push\njobs:\n  test:\n    runs-on: ubuntu-latest"),
            ("php", "<?php\nfunction add($a, $b) { return $a + $b; }\necho add(1, 2);"),
            ("ruby", "def greet(name)\n  puts \"Hello #{name}\"\nend\n[1, 2].each do |x|\n  puts x\nend"),
        ];
        for (expected, code) in cases {
            assert_eq!(language(code), Some(expected), "{code}");
        }
    }

    #[test]
    fn prose_and_short_text_are_left() {
        assert_eq!(language("hello there, how are you"), None);
        assert_eq!(language("x"), None);
        assert_eq!(language(""), None);
        assert_eq!(language("1. first\n2. second"), None);
    }
}
