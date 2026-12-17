//! The fixed action vocabulary (plan §3.3).
//!
//! Deliberately small and closed. Plan §3.3: "SLMs do better with fewer,
//! well-specified tools than a large flexible toolset."
//!
//! Each tool declares its arguments in a **fixed order**. That order is not
//! cosmetic: `grammar.rs` emits the JSON object with keys in exactly this
//! sequence, so the model never has to choose a key ordering, and no
//! permutation of keys is representable in the grammar. One less degree of
//! freedom is one less way for a 1B model to be creative.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Tool {
    FileRead,
    FileWrite,
    FileEdit,
    ShellExec,
    Search,
    HttpFetch,
    // Stand-in bench contract vocabulary (fixtures/README.md), added attempt_0004.
    ReadFile,
    ListDir,
    WriteFile,
    RunCmd,
    Done,
}

/// What kind of value an argument holds. Drives both grammar emission and the
/// syntactic type check — they read the same table, so they cannot drift apart.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArgKind {
    /// Absolute filesystem path. Root-constrained in the grammar, re-checked
    /// lexically by the semantic pass.
    Path,
    /// Free text.
    Text,
    /// Shell command line. First word (argv0) is allowlist-constrained.
    Shell,
    /// Non-negative integer.
    Int,
    /// URL.
    Url,
    /// Array of 1..=N strings, executed directly (no shell). First element is
    /// allowlist-constrained.
    Argv,
}

#[derive(Debug, Clone, Copy)]
pub struct ArgSpec {
    pub name: &'static str,
    pub kind: ArgKind,
}

const fn a(name: &'static str, kind: ArgKind) -> ArgSpec {
    ArgSpec { name, kind }
}

// Hoisted into `const` items so they live in static memory and `args()` can
// hand out `&'static [ArgSpec]`.
const ARGS_FILE_READ: &[ArgSpec] = &[a("path", ArgKind::Path)];
const ARGS_FILE_WRITE: &[ArgSpec] = &[a("path", ArgKind::Path), a("content", ArgKind::Text)];
const ARGS_FILE_EDIT: &[ArgSpec] = &[
    a("path", ArgKind::Path),
    a("find", ArgKind::Text),
    a("replace", ArgKind::Text),
];
const ARGS_SHELL_EXEC: &[ArgSpec] = &[a("cmd", ArgKind::Shell), a("timeout_ms", ArgKind::Int)];
const ARGS_SEARCH: &[ArgSpec] = &[a("query", ArgKind::Text), a("path", ArgKind::Path)];
const ARGS_HTTP_FETCH: &[ArgSpec] = &[a("url", ArgKind::Url)];
const ARGS_READ_FILE: &[ArgSpec] = &[a("path", ArgKind::Path)];
const ARGS_LIST_DIR: &[ArgSpec] = &[a("path", ArgKind::Path)];
const ARGS_WRITE_FILE: &[ArgSpec] = &[a("path", ArgKind::Path), a("content", ArgKind::Text)];
const ARGS_RUN_CMD: &[ArgSpec] = &[a("argv", ArgKind::Argv)];
const ARGS_DONE: &[ArgSpec] = &[a("summary", ArgKind::Text)];

impl Tool {
    pub fn as_str(self) -> &'static str {
        match self {
            Tool::FileRead => "file_read",
            Tool::FileWrite => "file_write",
            Tool::FileEdit => "file_edit",
            Tool::ShellExec => "shell_exec",
            Tool::Search => "search",
            Tool::HttpFetch => "http_fetch",
            Tool::ReadFile => "read_file",
            Tool::ListDir => "list_dir",
            Tool::WriteFile => "write_file",
            Tool::RunCmd => "run_cmd",
            Tool::Done => "done",
        }
    }

    pub fn parse(s: &str) -> Option<Tool> {
        Some(match s {
            "file_read" => Tool::FileRead,
            "file_write" => Tool::FileWrite,
            "file_edit" => Tool::FileEdit,
            "shell_exec" => Tool::ShellExec,
            "search" => Tool::Search,
            "http_fetch" => Tool::HttpFetch,
            "read_file" => Tool::ReadFile,
            "list_dir" => Tool::ListDir,
            "write_file" => Tool::WriteFile,
            "run_cmd" => Tool::RunCmd,
            "done" => Tool::Done,
            _ => return None,
        })
    }

    /// Arguments, in canonical emission order. All arguments are required;
    /// optionality is another degree of freedom we do not want an SLM to have.
    pub fn args(self) -> &'static [ArgSpec] {
        match self {
            Tool::FileRead => ARGS_FILE_READ,
            Tool::FileWrite => ARGS_FILE_WRITE,
            Tool::FileEdit => ARGS_FILE_EDIT,
            Tool::ShellExec => ARGS_SHELL_EXEC,
            Tool::Search => ARGS_SEARCH,
            Tool::HttpFetch => ARGS_HTTP_FETCH,
            Tool::ReadFile => ARGS_READ_FILE,
            Tool::ListDir => ARGS_LIST_DIR,
            Tool::WriteFile => ARGS_WRITE_FILE,
            Tool::RunCmd => ARGS_RUN_CMD,
            Tool::Done => ARGS_DONE,
        }
    }

    /// Whether this tool changes state. The runtime uses this to decide whether
    /// a dry-run is meaningful; the semantic pass uses it for step ordering.
    pub fn is_mutating(self) -> bool {
        matches!(
            self,
            Tool::FileWrite | Tool::FileEdit | Tool::ShellExec | Tool::WriteFile | Tool::RunCmd
        )
    }

    pub const ALL: &'static [Tool] = &[
        Tool::FileRead,
        Tool::FileWrite,
        Tool::FileEdit,
        Tool::ShellExec,
        Tool::Search,
        Tool::HttpFetch,
        Tool::ReadFile,
        Tool::ListDir,
        Tool::WriteFile,
        Tool::RunCmd,
        Tool::Done,
    ];
}

/// A parsed action. `args` is a `BTreeMap` so that iteration is key-sorted and
/// therefore canonical — the failure-cache fingerprint (§3) depends on two
/// equivalent actions hashing identically regardless of emission order.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Action {
    pub tool: Tool,
    pub args: BTreeMap<String, ArgValue>,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(untagged)]
pub enum ArgValue {
    Str(String),
    Int(u64),
    /// Array argument (`argv`). Items may be any supported value so that a
    /// wrong-typed element is reported by the validator, not lost at parse.
    List(Vec<ArgValue>),
}

impl ArgValue {
    pub fn as_str(&self) -> Option<&str> {
        match self {
            ArgValue::Str(s) => Some(s),
            _ => None,
        }
    }
    pub fn as_int(&self) -> Option<u64> {
        match self {
            ArgValue::Int(i) => Some(*i),
            _ => None,
        }
    }
    /// Canonical text form, used for the fingerprint.
    pub fn canonical(&self) -> String {
        match self {
            ArgValue::Str(s) => format!("s:{}", s),
            ArgValue::Int(i) => format!("i:{}", i),
            ArgValue::List(v) => format!(
                "l:[{}]",
                v.iter().map(|x| x.canonical()).collect::<Vec<_>>().join(",")
            ),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ParseErrorKind {
    /// Not a JSON value at all (prose, fence, truncated, trailing text).
    NotJson,
    /// JSON, but not the action shape (top level, keys, args container).
    Shape,
    UnknownTool,
    /// An argument value of an unsupported JSON type.
    ArgType,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParseError {
    /// Coarse class, so callers (and the differential test) can tell "not JSON"
    /// from "JSON but wrong shape" without string matching.
    pub kind: ParseErrorKind,
    pub reason: String,
    /// Fed verbatim to the repair loop (plan §3.3): the model gets told the
    /// specific error, not a generic "invalid action".
    pub repair_hint: String,
}

/// Parse a model emission into an `Action`.
///
/// This is intentionally strict, not forgiving-by-guessing: no key renaming, no
/// type coercion, no trailing-comma rescue. Plan §2 wants a "strict, forgiving
/// parser + repair loop" — the forgiveness lives in the *repair loop* (re-prompt
/// with the exact error), not in the parser silently inventing intent. A parser
/// that guesses is a parser that executes something the operator never approved.
pub fn parse_action(raw: &str) -> Result<Action, ParseError> {
    let trimmed = raw.trim();
    let v: serde_json::Value = serde_json::from_str(trimmed).map_err(|e| ParseError {
        kind: ParseErrorKind::NotJson,
        reason: format!("not valid JSON: {}", e),
        repair_hint: "Emit exactly one JSON object and nothing else: no prose, no markdown fences.".into(),
    })?;

    let obj = v.as_object().ok_or_else(|| ParseError {
        kind: ParseErrorKind::Shape,
        reason: "top level is not a JSON object".into(),
        repair_hint: "The action must be a JSON object with keys \"tool\" and \"args\".".into(),
    })?;

    for k in obj.keys() {
        if k != "tool" && k != "args" {
            return Err(ParseError {
                kind: ParseErrorKind::Shape,
                reason: format!("unexpected top-level key {:?}", k),
                repair_hint: "The action object has exactly two keys: \"tool\" and \"args\".".into(),
            });
        }
    }

    let tool_str = obj
        .get("tool")
        .and_then(|t| t.as_str())
        .ok_or_else(|| ParseError {
            kind: ParseErrorKind::Shape,
            reason: "missing or non-string \"tool\"".into(),
            repair_hint: "Set \"tool\" to a string naming one of the permitted tools.".into(),
        })?;

    let tool = Tool::parse(tool_str).ok_or_else(|| ParseError {
        kind: ParseErrorKind::UnknownTool,
        reason: format!("unknown tool {:?}", tool_str),
        repair_hint: format!(
            "\"tool\" must be one of: {}.",
            Tool::ALL
                .iter()
                .map(|t| t.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        ),
    })?;

    let args_obj = obj
        .get("args")
        .and_then(|a| a.as_object())
        .ok_or_else(|| ParseError {
            kind: ParseErrorKind::Shape,
            reason: "missing or non-object \"args\"".into(),
            repair_hint: "\"args\" must be a JSON object.".into(),
        })?;

    let mut args = BTreeMap::new();
    for (k, val) in args_obj {
        args.insert(k.clone(), json_to_arg(k, val)?);
    }

    Ok(Action { tool, args })
}

fn json_to_arg(k: &str, val: &serde_json::Value) -> Result<ArgValue, ParseError> {
    Ok(match val {
        serde_json::Value::String(s) => ArgValue::Str(s.clone()),
        serde_json::Value::Number(n) => match n.as_u64() {
            Some(u) => ArgValue::Int(u),
            None => {
                return Err(ParseError {
                    kind: ParseErrorKind::ArgType,
                    reason: format!("argument {:?} is not a non-negative integer", k),
                    repair_hint: format!("Argument \"{}\" must be a whole number >= 0.", k),
                })
            }
        },
        serde_json::Value::Array(items) => {
            let mut out = Vec::with_capacity(items.len());
            for it in items {
                if matches!(it, serde_json::Value::Array(_)) {
                    return Err(ParseError {
                        kind: ParseErrorKind::ArgType,
                        reason: format!("argument {:?} contains a nested array", k),
                        repair_hint: format!("Argument \"{}\" must be a flat list of strings.", k),
                    });
                }
                out.push(json_to_arg(k, it)?);
            }
            ArgValue::List(out)
        }
        _ => {
            return Err(ParseError {
                kind: ParseErrorKind::ArgType,
                reason: format!("argument {:?} has unsupported type", k),
                repair_hint: format!("Argument \"{}\" must be a string, a whole number or a list of strings.", k),
            })
        }
    })
}

/// Stable 64-bit fingerprint over (tool, sorted args). FNV-1a — not
/// cryptographic, and not meant to be: it exists so the failure cache (§3) can
/// ask "have I tried this exact call before" in O(1) before falling back to the
/// more expensive semantic-similarity query.
pub fn fingerprint(action: &Action) -> String {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    let mut feed = |bytes: &[u8]| {
        for b in bytes {
            h ^= *b as u64;
            h = h.wrapping_mul(0x100_0000_01b3);
        }
    };
    feed(action.tool.as_str().as_bytes());
    for (k, v) in &action.args {
        feed(b"\x1f");
        feed(k.as_bytes());
        feed(b"\x1e");
        feed(v.canonical().as_bytes());
    }
    format!("{:016x}", h)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_minimal_action() {
        let a = parse_action(r#"{"tool":"file_read","args":{"path":"/etc/mpodol/app.conf"}}"#).unwrap();
        assert_eq!(a.tool, Tool::FileRead);
        assert_eq!(a.args["path"].as_str(), Some("/etc/mpodol/app.conf"));
    }

    #[test]
    fn rejects_markdown_fenced_emission() {
        // A very common SLM failure: wrapping the JSON in a code fence.
        let e = parse_action("```json\n{\"tool\":\"file_read\",\"args\":{}}\n```").unwrap_err();
        assert!(e.repair_hint.contains("markdown"), "hint was: {}", e.repair_hint);
    }

    #[test]
    fn rejects_unknown_tool_with_enumerated_hint() {
        let e = parse_action(r#"{"tool":"delete_everything","args":{}}"#).unwrap_err();
        assert!(e.reason.contains("unknown tool"));
        assert!(e.repair_hint.contains("file_read"));
    }

    /// P0-12, parser side. The grammar used to be able to spell `0050`; the
    /// parser always refused it. Both halves now agree, and this test pins the
    /// parser half regardless of what the grammar does — the two layers must be
    /// independently checkable, same principle as grammar vs. validator.
    #[test]
    fn parse_rejects_leading_zero_integer() {
        let e = parse_action(
            r#"{"tool":"shell_exec","args":{"cmd":"systemctl","timeout_ms":0050}}"#,
        )
        .unwrap_err();
        assert!(e.reason.contains("not valid JSON"), "reason: {}", e.reason);

        // A bare zero is valid JSON and must still parse.
        let ok = parse_action(r#"{"tool":"shell_exec","args":{"cmd":"systemctl","timeout_ms":0}}"#)
            .unwrap();
        assert_eq!(ok.args["timeout_ms"].as_int(), Some(0));
    }

    #[test]
    fn rejects_negative_integer() {
        let e =
            parse_action(r#"{"tool":"shell_exec","args":{"cmd":"ls","timeout_ms":-5}}"#).unwrap_err();
        assert!(e.reason.contains("non-negative"));
    }

    #[test]
    fn fingerprint_is_order_independent_and_value_sensitive() {
        let a = parse_action(r#"{"tool":"file_edit","args":{"path":"/p","find":"a","replace":"b"}}"#)
            .unwrap();
        let b = parse_action(r#"{"tool":"file_edit","args":{"replace":"b","find":"a","path":"/p"}}"#)
            .unwrap();
        let c = parse_action(r#"{"tool":"file_edit","args":{"path":"/p","find":"a","replace":"X"}}"#)
            .unwrap();
        assert_eq!(fingerprint(&a), fingerprint(&b), "key order must not matter");
        assert_ne!(fingerprint(&a), fingerprint(&c), "values must matter");
    }

    #[test]
    fn every_tool_has_unique_arg_names() {
        for t in Tool::ALL {
            let mut seen = vec![];
            for s in t.args() {
                assert!(!seen.contains(&s.name), "{} has duplicate arg {}", t.as_str(), s.name);
                seen.push(s.name);
            }
        }
    }
}
