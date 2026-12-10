//! Native `pytest-dotenv`: python-dotenv `.env` parsing and the env rules it produces.
//!
//! pytest-dotenv loads `env_files` (ini, default `.env`, each found by searching upward from the
//! cwd) in `pytest_load_initial_conftests`, before pytest-env, and `--envfile` (always overriding)
//! in `pytest_sessionstart`. kyto resolves the files on the host into `EnvRule`s that workers
//! apply with the pytest-env rules: `env_files` rules go first, `--envfile` rules last.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

use super::{EnvRule, KytoConfig};

/// One `.env` binding: `KEY=value`, or `KEY` alone (value `None`, never set).
type DotenvBinding = (String, Option<String>);

impl KytoConfig {
    /// Add pytest-dotenv's rules: `env_files` before the pytest-env rules, `--envfile` after them.
    pub fn apply_dotenv(&mut self, envfile: Option<&str>) {
        let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
        let mut environ: HashMap<String, String> = std::env::vars_os()
            .filter_map(|(k, v)| Some((k.into_string().ok()?, v.into_string().ok()?)))
            .collect();
        let (before, after) = dotenv_rules(&self.ini_values, envfile, &cwd, &mut environ);
        self.env.splice(0..0, before);
        self.env.extend(after);
    }
}

/// Resolve pytest-dotenv's env rules against `environ`, which is updated as each file loads.
/// Returns `(env_files rules, --envfile rules)`.
fn dotenv_rules(
    ini: &HashMap<String, serde_json::Value>,
    envfile: Option<&str>,
    cwd: &Path,
    environ: &mut HashMap<String, String>,
) -> (Vec<EnvRule>, Vec<EnvRule>) {
    let override_existing = ini_bool(ini.get("env_override_existing_values"));
    let files = ini
        .get("env_files")
        .map(ini_linelist)
        .unwrap_or_else(|| vec![".env".to_string()]);
    let mut before = Vec::new();
    for name in &files {
        if let Some(path) = find_dotenv(cwd, name) {
            load_dotenv(&path, override_existing, environ, &mut before);
        }
    }
    let mut after = Vec::new();
    if let Some(path) = envfile {
        load_dotenv(&cwd.join(path), true, environ, &mut after);
    }
    (before, after)
}

/// Expand `${VAR}` and `${VAR:-default}` like python-dotenv. `lookup` returns `Some(None)` for
/// a name bound without a value (it expands to an empty string).
fn interpolate(value: &str, lookup: impl Fn(&str) -> Option<Option<String>>) -> String {
    let mut out = String::with_capacity(value.len());
    let mut rest = value;
    while let Some(start) = rest.find("${") {
        let body = &rest[start + 2..];
        let Some(end) = body.find('}') else { break };
        let inner = &body[..end];
        let (name, default) = match inner.find(':') {
            Some(i) => match inner[i..].strip_prefix(":-") {
                Some(d) => (&inner[..i], Some(d)),
                // `${A:x}` is not a variable: emit `$` and rescan after it.
                None => {
                    out.push_str(&rest[..start + 1]);
                    rest = &rest[start + 1..];
                    continue;
                }
            },
            None => (inner, None),
        };
        out.push_str(&rest[..start]);
        match lookup(name) {
            Some(v) => out.push_str(v.as_deref().unwrap_or("")),
            None => out.push_str(default.unwrap_or("")),
        }
        rest = &body[end + 1..];
    }
    out.push_str(rest);
    out
}

/// python-dotenv `load_dotenv(path, override=...)`: parse, interpolate, then set each key
/// (existing keys are kept unless `override_existing`).
fn load_dotenv(
    path: &Path,
    override_existing: bool,
    environ: &mut HashMap<String, String>,
    rules: &mut Vec<EnvRule>,
) {
    if dotenv_disabled(environ) || !path.is_file() {
        return;
    }
    let Ok(raw) = fs::read_to_string(path) else {
        return;
    };
    // Python's text mode turns `\r\n` and `\r` into `\n`.
    let content = raw.replace("\r\n", "\n").replace('\r', "\n");
    let mut resolved: Vec<DotenvBinding> = Vec::new();
    for (key, value) in parse_dotenv(&content) {
        let value = value.map(|v| {
            interpolate(&v, |name| {
                let file = resolved
                    .iter()
                    .find(|(k, _)| k == name)
                    .map(|(_, v)| v.clone());
                let env = environ.get(name).map(|v| Some(v.clone()));
                if override_existing {
                    file.or(env)
                } else {
                    env.or(file)
                }
            })
        });
        push_binding(&mut resolved, key, value);
    }
    for (key, value) in resolved {
        if environ.contains_key(&key) && !override_existing {
            continue;
        }
        let Some(value) = value else { continue };
        environ.insert(key.clone(), value.clone());
        rules.push(EnvRule {
            key,
            value,
            skip_if_set: !override_existing,
            transform: false,
            unset: false,
        });
    }
}

/// python-dotenv `find_dotenv(name, usecwd=True)`: first `<dir>/<name>` file from cwd upward.
fn find_dotenv(cwd: &Path, name: &str) -> Option<PathBuf> {
    cwd.ancestors()
        .map(|dir| dir.join(name))
        .find(|candidate| candidate.is_file())
}

/// python-dotenv skips loading when `PYTHON_DOTENV_DISABLED` is truthy.
fn dotenv_disabled(environ: &HashMap<String, String>) -> bool {
    environ
        .get("PYTHON_DOTENV_DISABLED")
        .is_some_and(|v| matches!(v.to_lowercase().as_str(), "1" | "true" | "t" | "yes" | "y"))
}

/// pytest `linelist` ini value: non-empty stripped lines, or a TOML array.
fn ini_linelist(value: &serde_json::Value) -> Vec<String> {
    match value {
        serde_json::Value::String(s) => s
            .split('\n')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .collect(),
        serde_json::Value::Array(items) => items
            .iter()
            .map(|v| match v {
                serde_json::Value::String(s) => s.clone(),
                other => other.to_string(),
            })
            .collect(),
        _ => Vec::new(),
    }
}

/// pytest `bool` ini value (`_strtobool` for strings).
fn ini_bool(value: Option<&serde_json::Value>) -> bool {
    match value {
        Some(serde_json::Value::Bool(b)) => *b,
        Some(serde_json::Value::String(s)) => matches!(
            s.trim().to_ascii_lowercase().as_str(),
            "y" | "yes" | "t" | "true" | "on" | "1"
        ),
        _ => false,
    }
}

/// Parse `.env` content like python-dotenv: comments, blank lines, `export `, single/double
/// quotes (with their escapes), inline ` #` comments on unquoted values. Statements it cannot
/// parse are skipped. Bindings come in file order, duplicates included.
fn parse_dotenv(content: &str) -> Vec<DotenvBinding> {
    let mut reader = Reader {
        s: content.strip_prefix('\u{feff}').unwrap_or(content),
        pos: 0,
    };
    let mut out = Vec::new();
    while reader.has_next() {
        if let Some(binding) = parse_binding(&mut reader) {
            out.push(binding);
        }
    }
    out
}

fn push_binding(out: &mut Vec<DotenvBinding>, key: String, value: Option<String>) {
    match out.iter_mut().find(|(k, _)| *k == key) {
        Some(slot) => slot.1 = value,
        None => out.push((key, value)),
    }
}

struct Reader<'a> {
    s: &'a str,
    pos: usize,
}

impl Reader<'_> {
    fn has_next(&self) -> bool {
        self.pos < self.s.len()
    }

    fn rest(&self) -> &str {
        &self.s[self.pos..]
    }

    fn peek(&self) -> Option<char> {
        self.rest().chars().next()
    }

    /// Consume chars while `pred` holds; returns the consumed slice.
    fn take_while(&mut self, pred: impl Fn(char) -> bool) -> &str {
        let start = self.pos;
        let len = self
            .rest()
            .find(|c: char| !pred(c))
            .unwrap_or(self.rest().len());
        self.pos += len;
        &self.s[start..self.pos]
    }
}

fn is_inline_ws(c: char) -> bool {
    c.is_whitespace() && c != '\r' && c != '\n'
}

/// python-dotenv `parse_binding`. `None` for blank/comment/error statements.
fn parse_binding(r: &mut Reader) -> Option<DotenvBinding> {
    r.take_while(char::is_whitespace);
    if !r.has_next() {
        return None;
    }
    match parse_statement(r) {
        Ok(binding) => binding,
        Err(()) => {
            // Skip the rest of the line (`[^\r\n]*(?:\r|\n|\r\n)?`).
            r.take_while(|c| c != '\r' && c != '\n');
            if matches!(r.peek(), Some('\r' | '\n')) {
                r.pos += 1;
            }
            None
        }
    }
}

fn parse_statement(r: &mut Reader) -> Result<Option<DotenvBinding>, ()> {
    if let Some(after) = r.rest().strip_prefix("export") {
        let ws = after.len() - after.trim_start_matches(is_inline_ws).len();
        if ws > 0 {
            r.pos += "export".len() + ws;
        }
    }
    let key = match r.peek() {
        Some('#') => None,
        Some('\'') => {
            r.pos += 1;
            let k = r.take_while(|c| c != '\'').to_string();
            if k.is_empty() || r.peek() != Some('\'') {
                return Err(());
            }
            r.pos += 1;
            Some(k)
        }
        _ => {
            let k = r.take_while(|c| c != '=' && c != '#' && !c.is_whitespace());
            if k.is_empty() {
                return Err(());
            }
            Some(k.to_string())
        }
    };
    r.take_while(is_inline_ws);
    let value = if r.peek() == Some('=') {
        r.pos += 1;
        let ws = r.take_while(is_inline_ws).len();
        if ws > 0 && r.peek() == Some('#') {
            Some(String::new())
        } else {
            Some(parse_value(r)?)
        }
    } else {
        None
    };
    // Optional inline comment, then end of line.
    let save = r.pos;
    r.take_while(is_inline_ws);
    if r.peek() == Some('#') {
        r.take_while(|c| c != '\r' && c != '\n');
    } else {
        r.pos = save;
    }
    r.take_while(is_inline_ws);
    if r.rest().starts_with("\r\n") {
        r.pos += 2;
    } else if matches!(r.peek(), Some('\r' | '\n')) {
        r.pos += 1;
    } else if r.has_next() {
        return Err(());
    }
    Ok(key.map(|k| (k, value)))
}

fn parse_value(r: &mut Reader) -> Result<String, ()> {
    match r.peek() {
        Some(q @ ('\'' | '"')) => {
            r.pos += 1;
            let start = r.pos;
            let mut chars = r.rest().char_indices();
            let end = loop {
                match chars.next() {
                    Some((_, '\\')) => {
                        chars.next().ok_or(())?;
                    }
                    Some((i, c)) if c == q => break i,
                    Some(_) => {}
                    None => return Err(()),
                }
            };
            let raw = &r.s[start..start + end];
            r.pos = start + end + 1;
            Ok(decode_escapes(raw, q == '"'))
        }
        None | Some('\r' | '\n') => Ok(String::new()),
        Some(_) => {
            let part = r.take_while(|c| c != '\r' && c != '\n');
            // Drop an inline comment (`\s+#.*`), then trailing whitespace.
            let mut cut = part.len();
            let mut prev_ws = false;
            for (i, c) in part.char_indices() {
                if c == '#' && prev_ws {
                    cut = i;
                    break;
                }
                prev_ws = c.is_whitespace();
            }
            Ok(part[..cut].trim_end().to_string())
        }
    }
}

/// Single quotes decode `\\` and `\'`; double quotes also `\"` and `\a\b\f\n\r\t\v`.
fn decode_escapes(raw: &str, double: bool) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut chars = raw.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        let decoded = match chars.peek() {
            Some('\\') => Some('\\'),
            Some('\'') => Some('\''),
            Some('"') if double => Some('"'),
            Some('a') if double => Some('\u{7}'),
            Some('b') if double => Some('\u{8}'),
            Some('f') if double => Some('\u{c}'),
            Some('n') if double => Some('\n'),
            Some('r') if double => Some('\r'),
            Some('t') if double => Some('\t'),
            Some('v') if double => Some('\u{b}'),
            _ => None,
        };
        match decoded {
            Some(d) => {
                out.push(d);
                chars.next();
            }
            None => out.push('\\'),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Last value per key, in first-seen order (python-dotenv `dotenv_values(interpolate=False)`).
    fn values(content: &str) -> Vec<(String, Option<String>)> {
        let mut out = Vec::new();
        for (k, v) in parse_dotenv(content) {
            push_binding(&mut out, k, v);
        }
        out
    }

    fn kv(pairs: &[(&str, Option<&str>)]) -> Vec<(String, Option<String>)> {
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.map(str::to_string)))
            .collect()
    }

    fn rules_map(rules: &[EnvRule]) -> Vec<(String, String, bool)> {
        rules
            .iter()
            .map(|r| (r.key.clone(), r.value.clone(), r.skip_if_set))
            .collect()
    }

    // Expected values below are python-dotenv 1.2 `dotenv_values` outputs.

    #[test]
    fn parses_comments_blank_lines_and_export() {
        assert_eq!(
            values("A=1\n# c\n\nB = 2 \nexport C=x\nexport  D=y\nexportE=z\n"),
            kv(&[
                ("A", Some("1")),
                ("B", Some("2")),
                ("C", Some("x")),
                ("D", Some("y")),
                ("exportE", Some("z")),
            ])
        );
    }

    #[test]
    fn parses_quotes_and_escapes() {
        assert_eq!(
            values("A='a b'\nB='it\\'s'\nC='x\\ny'\nD='${X}'\n"),
            kv(&[
                ("A", Some("a b")),
                ("B", Some("it's")),
                ("C", Some("x\\ny")),
                ("D", Some("${X}")),
            ])
        );
        assert_eq!(
            values(
                "A=\"a\\nb\"\nB=\"q\\\"x\"\nC=\"t\\tx\\\\y\"\nD=\"multi\nline\"\nE=\"\\u00e9\"\n"
            ),
            kv(&[
                ("A", Some("a\nb")),
                ("B", Some("q\"x")),
                ("C", Some("t\tx\\y")),
                ("D", Some("multi\nline")),
                ("E", Some("\\u00e9")),
            ])
        );
        assert_eq!(
            values("'Q K'=1\nA = \"spaced\" # c\nB='single' #c\nC=\"x\"#c\nD=a\\nb\n"),
            kv(&[
                ("Q K", Some("1")),
                ("A", Some("spaced")),
                ("B", Some("single")),
                ("C", Some("x")),
                ("D", Some("a\\nb")),
            ])
        );
    }

    #[test]
    fn parses_inline_comments_on_unquoted_values() {
        assert_eq!(
            values("A=val # comment\nB=val#notcomment\nC= # empty\nD=#novalue\nE=  spaced  \n"),
            kv(&[
                ("A", Some("val")),
                ("B", Some("val#notcomment")),
                ("C", Some("")),
                ("D", Some("#novalue")),
                ("E", Some("spaced")),
            ])
        );
    }

    #[test]
    fn skips_bad_statements_and_keeps_bare_keys() {
        assert_eq!(
            values("A\nB=\nC=\"x\" trailing\nD=ok\n=bad\nE='unterminated\nF=1\n"),
            kv(&[
                ("A", None),
                ("B", Some("")),
                ("D", Some("ok")),
                ("F", Some("1"))
            ])
        );
        assert_eq!(
            values("\u{feff}A=bom\r\nB=crlf\r\n"),
            kv(&[("A", Some("bom")), ("B", Some("crlf"))])
        );
        assert_eq!(values("A=1\nA=2\n"), kv(&[("A", Some("2"))]));
    }

    #[test]
    fn interpolates_like_python_dotenv() {
        let env: HashMap<&str, Option<&str>> = [("A", Some("hi")), ("N", None)].into();
        let lookup = |name: &str| env.get(name).map(|v| v.map(str::to_string));
        assert_eq!(
            interpolate("${A}-${MISSING:-def}-${MISSING}", lookup),
            "hi-def-"
        );
        assert_eq!(interpolate("${A:-zz}", lookup), "hi");
        assert_eq!(interpolate("$A ${A ${N:-d}", lookup), "$A d");
        assert_eq!(interpolate("${A", lookup), "${A");
        assert_eq!(
            interpolate("${N:-d}|${A:x}|${A:-a:b}", lookup),
            "|${A:x}|hi"
        );
        assert_eq!(interpolate("${X:-a:b}", lookup), "a:b");
    }

    #[test]
    fn env_files_default_search_upward_and_respect_existing_values() {
        let tmp = tempfile::tempdir().unwrap();
        let sub = tmp.path().join("a/b");
        fs::create_dir_all(&sub).unwrap();
        fs::write(
            tmp.path().join(".env"),
            "KEEP=file\nNEW=${KEEP}-${HOME_X}\nBARE\n",
        )
        .unwrap();
        let mut environ: HashMap<String, String> = [("KEEP".to_string(), "env".to_string())].into();
        let (before, after) = dotenv_rules(&HashMap::new(), None, &sub, &mut environ);
        // Existing values win, also inside interpolation; bare keys are never set.
        assert_eq!(
            rules_map(&before),
            vec![("NEW".to_string(), "env-".to_string(), true)]
        );
        assert!(after.is_empty());
        assert_eq!(environ["NEW"], "env-");
    }

    #[test]
    fn env_files_ini_override_and_envfile_order() {
        let tmp = tempfile::tempdir().unwrap();
        let cwd = tmp.path();
        fs::write(cwd.join("one.env"), "A=one\nB=one\n").unwrap();
        fs::write(cwd.join("two.env"), "B=two-${A}\n").unwrap();
        fs::write(cwd.join("cli.env"), "A=cli\n").unwrap();
        let ini: HashMap<String, serde_json::Value> = [
            (
                "env_files".to_string(),
                serde_json::json!("\n  one.env\n  missing.env\n  two.env"),
            ),
            (
                "env_override_existing_values".to_string(),
                serde_json::json!("1"),
            ),
        ]
        .into();
        let mut environ: HashMap<String, String> = [("A".to_string(), "env".to_string())].into();
        let (before, after) = dotenv_rules(&ini, Some("cli.env"), cwd, &mut environ);
        assert_eq!(
            rules_map(&before),
            vec![
                ("A".to_string(), "one".to_string(), false),
                ("B".to_string(), "one".to_string(), false),
                ("B".to_string(), "two-one".to_string(), false),
            ]
        );
        assert_eq!(
            rules_map(&after),
            vec![("A".to_string(), "cli".to_string(), false)]
        );

        // TOML list form; an empty list loads nothing.
        let ini: HashMap<String, serde_json::Value> =
            [("env_files".to_string(), serde_json::json!([]))].into();
        let (before, _) = dotenv_rules(&ini, None, cwd, &mut HashMap::new());
        assert!(before.is_empty());
    }

    #[test]
    fn python_dotenv_disabled_skips_loading() {
        let tmp = tempfile::tempdir().unwrap();
        fs::write(tmp.path().join(".env"), "A=1\n").unwrap();
        let mut environ: HashMap<String, String> =
            [("PYTHON_DOTENV_DISABLED".to_string(), "True".to_string())].into();
        let (before, _) = dotenv_rules(&HashMap::new(), None, tmp.path(), &mut environ);
        assert!(before.is_empty());
    }
}
