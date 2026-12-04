//! Methods callable on values (`n.upper()`, `s.pad(2)` …), following the FileBot function reference.
//!
//! The registry is open for extension: new methods are registered without touching the evaluator.

use std::collections::HashMap;
use std::fmt;
use std::sync::OnceLock;

use regex::NoExpand;

use crate::error::EvalError;
use crate::ops;
use crate::pattern::{compile, pattern_text};
use crate::value::Value;

/// Signature of a method: `(target, arguments) -> result`.
pub type MethodFn = fn(&Value, &[Value]) -> Result<Value, EvalError>;

/// Name → implementation table.
#[derive(Clone, Default)]
pub struct MethodRegistry {
    methods: HashMap<String, MethodFn>,
}

impl fmt::Debug for MethodRegistry {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut names: Vec<&String> = self.methods.keys().collect();
        names.sort();
        f.debug_struct("MethodRegistry")
            .field("methods", &names)
            .finish()
    }
}

impl MethodRegistry {
    /// A registry without any methods.
    pub fn empty() -> Self {
        Self::default()
    }

    /// A registry with all built-in methods.
    pub fn standard() -> Self {
        let mut r = Self::empty();
        let builtins: [(&str, MethodFn); 38] = [
            ("pad", pad),
            ("lower", lower),
            ("toLowerCase", lower),
            ("upper", upper),
            ("toUpperCase", upper),
            ("trim", trim),
            ("space", space),
            ("colon", colon),
            ("slash", slash),
            ("replace", replace),
            ("replaceAll", replace_all),
            ("removeAll", remove_all),
            ("upperInitial", upper_initial),
            ("lowerTrail", lower_trail),
            ("sortName", sort_name),
            ("initialName", initial_name),
            ("before", before),
            ("after", after),
            ("replaceTrailingBrackets", replace_trailing_brackets),
            ("replacePart", replace_part),
            ("acronym", acronym),
            ("match", match_first),
            ("matchAll", match_all),
            ("validateFileName", validate_file_name),
            ("round", round),
            ("joining", joining),
            ("join", join),
            ("size", size),
            ("length", size),
            ("first", first),
            ("last", last),
            ("contains", contains),
            ("toString", to_string),
            ("sort", sort),
            ("unique", unique),
            ("isEmpty", is_empty),
            ("startsWith", starts_with),
            ("endsWith", ends_with),
        ];
        for (name, f) in builtins {
            r.register(name, f);
        }
        r
    }

    /// A process-wide shared standard registry.
    pub fn shared() -> &'static MethodRegistry {
        static SHARED: OnceLock<MethodRegistry> = OnceLock::new();
        SHARED.get_or_init(MethodRegistry::standard)
    }

    pub fn register(&mut self, name: impl Into<String>, method: MethodFn) {
        self.methods.insert(name.into(), method);
    }

    pub fn contains(&self, name: &str) -> bool {
        self.methods.contains_key(name)
    }

    pub fn call(&self, name: &str, target: &Value, args: &[Value]) -> Result<Value, EvalError> {
        match self.methods.get(name) {
            Some(method) => method(target, args),
            None => Err(no_method(name, target)),
        }
    }
}

// ---------------------------------------------------------------- helpers

fn no_method(method: &str, target: &Value) -> EvalError {
    EvalError::NoSuchMethod {
        method: method.to_string(),
        type_name: target.type_name().to_string(),
    }
}

fn invalid(method: &str, reason: impl Into<String>) -> EvalError {
    EvalError::InvalidArguments {
        method: method.to_string(),
        reason: reason.into(),
    }
}

fn arity(method: &str, args: &[Value], min: usize, max: usize) -> Result<(), EvalError> {
    if args.len() < min || args.len() > max {
        return Err(invalid(
            method,
            format!("expected {min} to {max} arguments, got {}", args.len()),
        ));
    }
    Ok(())
}

/// The target as text. Lists have no string methods.
fn text(method: &str, target: &Value) -> Result<String, EvalError> {
    match target {
        Value::List(_) => Err(no_method(method, target)),
        other => Ok(other.to_string()),
    }
}

fn list<'v>(method: &str, target: &'v Value) -> Result<&'v [Value], EvalError> {
    match target {
        Value::List(items) => Ok(items),
        other => Err(no_method(method, other)),
    }
}

fn str_arg(args: &[Value], i: usize, default: &str) -> String {
    args.get(i)
        .map_or_else(|| default.to_string(), pattern_text)
}

fn int_arg(method: &str, args: &[Value], i: usize, default: i64) -> Result<i64, EvalError> {
    match args.get(i) {
        None => Ok(default),
        Some(Value::Int(n)) => Ok(*n),
        Some(Value::Float(f)) => Ok(*f as i64),
        Some(Value::Str(s)) => s
            .trim()
            .parse()
            .map_err(|_| invalid(method, format!("'{s}' is not a number"))),
        Some(other) => Err(invalid(
            method,
            format!("expected a number, got {}", other.type_name()),
        )),
    }
}

fn s(value: impl Into<String>) -> Value {
    Value::Str(value.into())
}

fn starts_word(previous: Option<char>) -> bool {
    previous.is_none_or(|p| !p.is_alphanumeric() && p != '\'')
}

// ---------------------------------------------------------------- string methods

/// `pad(length, padding = "0")`: left-pad to length.
fn pad(target: &Value, args: &[Value]) -> Result<Value, EvalError> {
    arity("pad", args, 1, 2)?;
    let len = int_arg("pad", args, 0, 0)?.max(0) as usize;
    let fill = str_arg(args, 1, "0").chars().next().unwrap_or('0');
    let value = text("pad", target)?;
    let count = value.chars().count();
    if count >= len {
        return Ok(s(value));
    }
    let mut out: String = std::iter::repeat_n(fill, len - count).collect();
    out.push_str(&value);
    Ok(s(out))
}

fn lower(target: &Value, args: &[Value]) -> Result<Value, EvalError> {
    arity("lower", args, 0, 0)?;
    Ok(s(text("lower", target)?.to_lowercase()))
}

fn upper(target: &Value, args: &[Value]) -> Result<Value, EvalError> {
    arity("upper", args, 0, 0)?;
    Ok(s(text("upper", target)?.to_uppercase()))
}

fn trim(target: &Value, args: &[Value]) -> Result<Value, EvalError> {
    arity("trim", args, 0, 0)?;
    Ok(s(text("trim", target)?.trim()))
}

/// `space(replacement)`: replace whitespace runs.
fn space(target: &Value, args: &[Value]) -> Result<Value, EvalError> {
    arity("space", args, 1, 1)?;
    let replacement = str_arg(args, 0, "");
    Ok(s(text("space", target)?
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(&replacement)))
}

/// `colon(replacement)`: replace colons including surrounding whitespace.
fn colon(target: &Value, args: &[Value]) -> Result<Value, EvalError> {
    arity("colon", args, 1, 1)?;
    let replacement = str_arg(args, 0, "");
    let value = text("colon", target)?;
    let mut out = String::with_capacity(value.len());
    let mut chars = value.chars().peekable();
    while let Some(c) = chars.next() {
        if c == ':' || c == '\u{2236}' {
            out.truncate(out.trim_end().len());
            while chars.peek().is_some_and(|c| c.is_whitespace()) {
                chars.next();
            }
            out.push_str(&replacement);
        } else {
            out.push(c);
        }
    }
    Ok(s(out))
}

/// `slash(replacement)`: replace slashes and backslashes.
fn slash(target: &Value, args: &[Value]) -> Result<Value, EvalError> {
    arity("slash", args, 1, 1)?;
    Ok(s(
        text("slash", target)?.replace(['/', '\\'], &str_arg(args, 0, ""))
    ))
}

/// `replace(search, replacement)`: literal replace; a regex literal as search replaces by pattern.
fn replace(target: &Value, args: &[Value]) -> Result<Value, EvalError> {
    arity("replace", args, 2, 2)?;
    let value = text("replace", target)?;
    let replacement = str_arg(args, 1, "");
    match &args[0] {
        Value::Pattern(p) => Ok(s(compile(p)?
            .replace_all(&value, replacement.as_str())
            .into_owned())),
        other => Ok(s(value.replace(&pattern_text(other), &replacement))),
    }
}

/// `replaceAll(pattern, replacement)`: regex replace with `$1` group references.
fn replace_all(target: &Value, args: &[Value]) -> Result<Value, EvalError> {
    arity("replaceAll", args, 2, 2)?;
    let value = text("replaceAll", target)?;
    let re = compile(&pattern_text(&args[0]))?;
    Ok(s(re
        .replace_all(&value, str_arg(args, 1, "").as_str())
        .into_owned()))
}

fn remove_all(target: &Value, args: &[Value]) -> Result<Value, EvalError> {
    arity("removeAll", args, 1, 1)?;
    let value = text("removeAll", target)?;
    Ok(s(compile(&pattern_text(&args[0]))?
        .replace_all(&value, "")
        .into_owned()))
}

/// Upper-case the first letter of every word.
fn upper_initial(target: &Value, args: &[Value]) -> Result<Value, EvalError> {
    arity("upperInitial", args, 0, 0)?;
    let mut out = String::new();
    let mut previous = None;
    for c in text("upperInitial", target)?.chars() {
        if starts_word(previous) {
            out.extend(c.to_uppercase());
        } else {
            out.push(c);
        }
        previous = Some(c);
    }
    Ok(s(out))
}

/// Lower-case everything but the first letter of every word.
fn lower_trail(target: &Value, args: &[Value]) -> Result<Value, EvalError> {
    arity("lowerTrail", args, 0, 0)?;
    let mut out = String::new();
    let mut previous = None;
    for c in text("lowerTrail", target)?.chars() {
        if starts_word(previous) {
            out.push(c);
        } else {
            out.extend(c.to_lowercase());
        }
        previous = Some(c);
    }
    Ok(s(out))
}

/// Drop a leading article: `The Walking Dead` → `Walking Dead`.
fn sort_name(target: &Value, args: &[Value]) -> Result<Value, EvalError> {
    arity("sortName", args, 0, 0)?;
    let value = text("sortName", target)?;
    for article in ["the ", "a ", "an "] {
        if value.len() > article.len()
            && value
                .get(..article.len())
                .is_some_and(|p| p.eq_ignore_ascii_case(article))
        {
            return Ok(s(value[article.len()..].trim_start()));
        }
    }
    Ok(s(value))
}

/// `James Cameron` → `J. Cameron`.
fn initial_name(target: &Value, args: &[Value]) -> Result<Value, EvalError> {
    arity("initialName", args, 0, 0)?;
    let value = text("initialName", target)?;
    let words: Vec<&str> = value.split_whitespace().collect();
    let Some((last, init)) = words.split_last() else {
        return Ok(s(value));
    };
    if init.is_empty() {
        return Ok(s(value));
    }
    let mut parts: Vec<String> = init
        .iter()
        .filter_map(|w| w.chars().next())
        .map(|c| format!("{}.", c.to_uppercase()))
        .collect();
    parts.push((*last).to_string());
    Ok(s(parts.join(" ")))
}

/// Substring before the first match, or the original value.
fn before(target: &Value, args: &[Value]) -> Result<Value, EvalError> {
    arity("before", args, 1, 1)?;
    let value = text("before", target)?;
    let cut = compile(&pattern_text(&args[0]))?
        .find(&value)
        .map(|m| m.start());
    Ok(s(match cut {
        Some(i) => value[..i].to_string(),
        None => value,
    }))
}

/// Substring after the first match, or the original value.
fn after(target: &Value, args: &[Value]) -> Result<Value, EvalError> {
    arity("after", args, 1, 1)?;
    let value = text("after", target)?;
    let cut = compile(&pattern_text(&args[0]))?
        .find(&value)
        .map(|m| m.end());
    Ok(s(match cut {
        Some(i) => value[i..].to_string(),
        None => value,
    }))
}

/// `The IT Crowd (UK)` → `The IT Crowd`.
fn replace_trailing_brackets(target: &Value, args: &[Value]) -> Result<Value, EvalError> {
    arity("replaceTrailingBrackets", args, 0, 1)?;
    let value = text("replaceTrailingBrackets", target)?;
    let replacement = str_arg(args, 0, "");
    let re = compile(r"\s*\([^()]*\)\s*$")?;
    Ok(s(re.replace(&value, NoExpand(&replacement)).trim_end()))
}

/// `Today Is the Day (1)` → `Today Is the Day, Part 1` with `replacePart(', Part $1')`.
fn replace_part(target: &Value, args: &[Value]) -> Result<Value, EvalError> {
    arity("replacePart", args, 0, 1)?;
    let value = text("replacePart", target)?;
    let replacement = str_arg(args, 0, "");
    for pattern in [r"\s*\((\d{1,3})\)\s*$", r"(?i)[\s,]*\bPart\s+(\d{1,3})\s*$"] {
        let re = compile(pattern)?;
        if re.is_match(&value) {
            return Ok(s(re.replace(&value, replacement.as_str()).trim_end()));
        }
    }
    Ok(s(value))
}

/// `Deep Space 9` → `DS9`.
fn acronym(target: &Value, args: &[Value]) -> Result<Value, EvalError> {
    arity("acronym", args, 0, 0)?;
    let out: String = text("acronym", target)?
        .split_whitespace()
        .filter_map(|word| {
            let word: String = word.chars().filter(|c| c.is_alphanumeric()).collect();
            if word.chars().all(|c| c.is_ascii_digit()) {
                Some(word)
            } else {
                word.chars().next().map(|c| c.to_uppercase().collect())
            }
        })
        .collect();
    Ok(s(out))
}

/// First match (group 1 if present); fails if there is no match.
fn match_first(target: &Value, args: &[Value]) -> Result<Value, EvalError> {
    arity("match", args, 1, 1)?;
    let value = text("match", target)?;
    let pattern = pattern_text(&args[0]);
    let re = compile(&pattern)?;
    let caps = re.captures(&value).ok_or(EvalError::NoMatch { pattern })?;
    Ok(s(caps
        .get(1)
        .or_else(|| caps.get(0))
        .map_or("", |m| m.as_str())))
}

/// All matches (group 1 if present); fails if there is no match.
fn match_all(target: &Value, args: &[Value]) -> Result<Value, EvalError> {
    arity("matchAll", args, 1, 1)?;
    let value = text("matchAll", target)?;
    let pattern = pattern_text(&args[0]);
    let re = compile(&pattern)?;
    let matches: Vec<Value> = re
        .captures_iter(&value)
        .filter_map(|c| c.get(1).or_else(|| c.get(0)).map(|m| s(m.as_str())))
        .collect();
    if matches.is_empty() {
        return Err(EvalError::NoMatch { pattern });
    }
    Ok(Value::List(matches))
}

/// Strip characters that are invalid in file names.
fn validate_file_name(target: &Value, args: &[Value]) -> Result<Value, EvalError> {
    arity("validateFileName", args, 0, 0)?;
    let cleaned: String = text("validateFileName", target)?
        .chars()
        .filter(|c| !r#"\/:*?"<>|"#.contains(*c) && !c.is_control())
        .collect();
    Ok(s(cleaned
        .trim()
        .trim_start_matches('.')
        .trim_end_matches(['.', ' '])
        .trim()))
}

fn contains(target: &Value, args: &[Value]) -> Result<Value, EvalError> {
    arity("contains", args, 1, 1)?;
    match target {
        Value::List(items) => Ok(Value::Bool(items.contains(&args[0]))),
        other => Ok(Value::Bool(
            text("contains", other)?.contains(&pattern_text(&args[0])),
        )),
    }
}

fn starts_with(target: &Value, args: &[Value]) -> Result<Value, EvalError> {
    arity("startsWith", args, 1, 1)?;
    Ok(Value::Bool(
        text("startsWith", target)?.starts_with(&pattern_text(&args[0])),
    ))
}

fn ends_with(target: &Value, args: &[Value]) -> Result<Value, EvalError> {
    arity("endsWith", args, 1, 1)?;
    Ok(Value::Bool(
        text("endsWith", target)?.ends_with(&pattern_text(&args[0])),
    ))
}

fn to_string(target: &Value, args: &[Value]) -> Result<Value, EvalError> {
    arity("toString", args, 0, 0)?;
    Ok(s(target.to_string()))
}

// ---------------------------------------------------------------- number methods

/// `round(precision = 0)`.
fn round(target: &Value, args: &[Value]) -> Result<Value, EvalError> {
    arity("round", args, 0, 1)?;
    let precision = int_arg("round", args, 0, 0)?;
    match target {
        Value::Int(_) => Ok(target.clone()),
        Value::Float(x) if precision <= 0 => Ok(Value::Int(x.round() as i64)),
        Value::Float(x) => {
            let factor = 10f64.powi(precision as i32);
            Ok(Value::Float((x * factor).round() / factor))
        }
        other => Err(no_method("round", other)),
    }
}

// ---------------------------------------------------------------- list methods

/// `joining(delimiter, prefix = "", suffix = "")`; fails on an empty list.
fn joining(target: &Value, args: &[Value]) -> Result<Value, EvalError> {
    arity("joining", args, 1, 3)?;
    let items: Vec<String> = match target {
        Value::List(items) => items.iter().map(ToString::to_string).collect(),
        other => vec![other.to_string()],
    };
    if items.is_empty() {
        return Err(EvalError::NoValue);
    }
    Ok(s(format!(
        "{}{}{}",
        str_arg(args, 1, ""),
        items.join(&str_arg(args, 0, "")),
        str_arg(args, 2, "")
    )))
}

fn join(target: &Value, args: &[Value]) -> Result<Value, EvalError> {
    arity("join", args, 0, 1)?;
    let items: Vec<String> = list("join", target)?
        .iter()
        .map(ToString::to_string)
        .collect();
    Ok(s(items.join(&str_arg(args, 0, ""))))
}

fn size(target: &Value, args: &[Value]) -> Result<Value, EvalError> {
    arity("size", args, 0, 0)?;
    match target {
        Value::List(items) => Ok(Value::from(items.len())),
        Value::Str(text) => Ok(Value::from(text.chars().count())),
        other => Err(no_method("size", other)),
    }
}

fn is_empty(target: &Value, args: &[Value]) -> Result<Value, EvalError> {
    arity("isEmpty", args, 0, 0)?;
    match target {
        Value::List(_) | Value::Str(_) => Ok(Value::Bool(target.is_empty())),
        other => Err(no_method("isEmpty", other)),
    }
}

fn first(target: &Value, args: &[Value]) -> Result<Value, EvalError> {
    arity("first", args, 0, 0)?;
    list("first", target)?
        .first()
        .cloned()
        .ok_or(EvalError::NoValue)
}

fn last(target: &Value, args: &[Value]) -> Result<Value, EvalError> {
    arity("last", args, 0, 0)?;
    list("last", target)?
        .last()
        .cloned()
        .ok_or(EvalError::NoValue)
}

fn sort(target: &Value, args: &[Value]) -> Result<Value, EvalError> {
    arity("sort", args, 0, 0)?;
    let mut items = list("sort", target)?.to_vec();
    items.sort_by(|a, b| ops::compare(a, b).unwrap_or_else(|_| a.to_string().cmp(&b.to_string())));
    Ok(Value::List(items))
}

fn unique(target: &Value, args: &[Value]) -> Result<Value, EvalError> {
    arity("unique", args, 0, 0)?;
    let mut out: Vec<Value> = Vec::new();
    for item in list("unique", target)? {
        if !out.contains(item) {
            out.push(item.clone());
        }
    }
    Ok(Value::List(out))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn call(name: &str, target: impl Into<Value>, args: &[Value]) -> Result<Value, EvalError> {
        MethodRegistry::shared().call(name, &target.into(), args)
    }

    fn ok(name: &str, target: impl Into<Value>, args: &[Value]) -> Value {
        call(name, target, args).unwrap()
    }

    fn v(text: &str) -> Value {
        Value::from(text)
    }

    fn list_of(items: &[&str]) -> Value {
        Value::List(items.iter().map(|i| v(i)).collect())
    }

    #[test]
    fn registry_basics() {
        let mut r = MethodRegistry::empty();
        assert!(!r.contains("pad"));
        assert!(matches!(
            r.call("pad", &v("1"), &[]).unwrap_err(),
            EvalError::NoSuchMethod { .. }
        ));
        r.register("pad", pad);
        assert!(r.contains("pad"));
        assert!(MethodRegistry::standard().contains("joining"));
        assert!(format!("{:?}", MethodRegistry::standard()).contains("upperInitial"));
    }

    #[test]
    fn arity_is_checked() {
        assert!(matches!(
            call("upper", "a", &[v("x")]).unwrap_err(),
            EvalError::InvalidArguments { .. }
        ));
        assert!(matches!(
            call("pad", "a", &[]).unwrap_err(),
            EvalError::InvalidArguments { .. }
        ));
    }

    #[test]
    fn string_methods_reject_lists() {
        assert!(matches!(
            call("upper", list_of(&["a"]), &[]).unwrap_err(),
            EvalError::NoSuchMethod { .. }
        ));
    }

    #[test]
    fn pad_numbers_and_strings() {
        assert_eq!(ok("pad", 1, &[2.into()]), v("01"));
        assert_eq!(ok("pad", "7", &[3.into(), v(" ")]), v("  7"));
        assert_eq!(ok("pad", 123, &[2.into()]), v("123"));
        assert_eq!(ok("pad", 5, &[v("2")]), v("05"));
        assert_eq!(ok("pad", 5, &[Value::Float(2.0)]), v("05"));
        assert!(call("pad", 5, &[v("x")]).is_err());
        assert!(call("pad", 5, &[Value::Bool(true)]).is_err());
    }

    #[test]
    fn case_methods() {
        assert_eq!(ok("lower", "Firefly", &[]), v("firefly"));
        assert_eq!(ok("toLowerCase", "AB", &[]), v("ab"));
        assert_eq!(ok("upper", "Firefly", &[]), v("FIREFLY"));
        assert_eq!(ok("toUpperCase", "ab", &[]), v("AB"));
        assert_eq!(ok("trim", "  a b ", &[]), v("a b"));
    }

    #[test]
    fn space_colon_slash() {
        assert_eq!(ok("space", "Doctor  Who", &[v("_")]), v("Doctor_Who"));
        assert_eq!(
            ok("colon", "Sissi: The Young Empress", &[v(" - ")]),
            v("Sissi - The Young Empress")
        );
        assert_eq!(ok("colon", "a : b∶c", &[v("-")]), v("a-b-c"));
        assert_eq!(
            ok("slash", "V_MPEG4/ISO\\AVC", &[v(".")]),
            v("V_MPEG4.ISO.AVC")
        );
    }

    #[test]
    fn replace_variants() {
        assert_eq!(
            ok("replace", "apple pie", &[v("apple"), v("orange")]),
            v("orange pie")
        );
        assert_eq!(ok("replace", "a.b", &[v("."), v("-")]), v("a-b"));
        assert_eq!(
            ok("replace", "a1b22", &[Value::Pattern(r"\d+".into()), v("#")]),
            v("a#b#")
        );
        assert_eq!(
            ok("replaceAll", "S01E02", &[v(r"S(\d+)E(\d+)"), v("${1}x$2")]),
            v("01x02")
        );
        assert_eq!(
            ok("removeAll", "Wham!", &[Value::Pattern("[!?.]+$".into())]),
            v("Wham")
        );
        assert!(call("replaceAll", "a", &[v("("), v("")]).is_err());
    }

    #[test]
    fn word_case_methods() {
        assert_eq!(
            ok("upperInitial", "the day a new demon was born", &[]),
            v("The Day A New Demon Was Born")
        );
        assert_eq!(ok("upperInitial", "don't stop", &[]), v("Don't Stop"));
        assert_eq!(ok("lowerTrail", "Gundam SEED", &[]), v("Gundam Seed"));
    }

    #[test]
    fn name_methods() {
        assert_eq!(ok("sortName", "The Walking Dead", &[]), v("Walking Dead"));
        assert_eq!(ok("sortName", "An Example", &[]), v("Example"));
        assert_eq!(ok("sortName", "Theory", &[]), v("Theory"));
        assert_eq!(ok("sortName", "Ünïcode", &[]), v("Ünïcode"));
        assert_eq!(ok("initialName", "James Cameron", &[]), v("J. Cameron"));
        assert_eq!(ok("initialName", "Cher", &[]), v("Cher"));
        assert_eq!(ok("initialName", "", &[]), v(""));
    }

    #[test]
    fn before_and_after() {
        assert_eq!(ok("before", "Title - Part 2", &[v(" - ")]), v("Title"));
        assert_eq!(ok("before", "Title", &[v("x")]), v("Title"));
        assert_eq!(ok("after", "Title - Part 2", &[v(" - ")]), v("Part 2"));
        assert_eq!(ok("after", "Title", &[v("x")]), v("Title"));
    }

    #[test]
    fn bracket_and_part_methods() {
        assert_eq!(
            ok("replaceTrailingBrackets", "The IT Crowd (UK)", &[]),
            v("The IT Crowd")
        );
        assert_eq!(
            ok("replaceTrailingBrackets", "Show (US)", &[v(" [$US]")]),
            v("Show [$US]")
        );
        assert_eq!(
            ok("replacePart", "Today Is the Day (1)", &[v(", Part $1")]),
            v("Today Is the Day, Part 1")
        );
        assert_eq!(
            ok("replacePart", "Today Is the Day, Part 2", &[v(" ($1)")]),
            v("Today Is the Day (2)")
        );
        assert_eq!(
            ok("replacePart", "Today Is the Day (1)", &[]),
            v("Today Is the Day")
        );
        assert_eq!(ok("replacePart", "No Part", &[]), v("No Part"));
    }

    #[test]
    fn acronym_method() {
        assert_eq!(ok("acronym", "Deep Space 9", &[]), v("DS9"));
        assert_eq!(
            ok("acronym", "star trek: the next generation", &[]),
            v("STTNG")
        );
    }

    #[test]
    fn match_methods() {
        assert_eq!(
            ok(
                "match",
                "Show.2019.1080p",
                &[Value::Pattern(r"\d{4}".into())]
            ),
            v("2019")
        );
        assert_eq!(
            ok("match", "S01E02", &[Value::Pattern(r"E(\d+)".into())]),
            v("02")
        );
        assert_eq!(
            call("match", "abc", &[Value::Pattern(r"\d".into())]).unwrap_err(),
            EvalError::NoMatch {
                pattern: r"\d".into()
            }
        );
        assert_eq!(
            ok("matchAll", "a1b2", &[Value::Pattern(r"\d".into())]),
            list_of(&["1", "2"])
        );
        assert_eq!(
            ok("matchAll", "a1b2", &[Value::Pattern(r"[a-z](\d)".into())]),
            list_of(&["1", "2"])
        );
        assert!(call("matchAll", "abc", &[Value::Pattern(r"\d".into())]).is_err());
    }

    #[test]
    fn validate_file_name_method() {
        assert_eq!(ok("validateFileName", ".hack", &[]), v("hack"));
        assert_eq!(
            ok("validateFileName", "a:b*c?\"d\"<e>|f/g\\h.", &[]),
            v("abcdefgh")
        );
    }

    #[test]
    fn predicates() {
        assert_eq!(ok("contains", "Firefly", &[v("ref")]), Value::Bool(true));
        assert_eq!(
            ok("contains", list_of(&["a", "b"]), &[v("b")]),
            Value::Bool(true)
        );
        assert_eq!(
            ok("contains", list_of(&["a"]), &[v("c")]),
            Value::Bool(false)
        );
        assert_eq!(ok("startsWith", "Firefly", &[v("Fire")]), Value::Bool(true));
        assert_eq!(ok("endsWith", "Firefly", &[v("x")]), Value::Bool(false));
        assert_eq!(ok("isEmpty", "", &[]), Value::Bool(true));
        assert_eq!(ok("isEmpty", list_of(&["a"]), &[]), Value::Bool(false));
        assert!(call("isEmpty", 1, &[]).is_err());
    }

    #[test]
    fn to_string_method() {
        assert_eq!(ok("toString", 5, &[]), v("5"));
        assert_eq!(ok("toString", list_of(&["a", "b"]), &[]), v("[a, b]"));
    }

    #[test]
    fn round_method() {
        assert_eq!(ok("round", 7.4, &[]), Value::Int(7));
        assert_eq!(ok("round", 1.23456, &[2.into()]), Value::Float(1.23));
        assert_eq!(ok("round", 7, &[]), Value::Int(7));
        assert!(call("round", "x", &[]).is_err());
    }

    #[test]
    fn joining_and_join() {
        let years = Value::List(vec![2001.into(), 2002.into()]);
        assert_eq!(
            ok("joining", years.clone(), &[v("-"), v("("), v(")")]),
            v("(2001-2002)")
        );
        assert_eq!(ok("joining", years.clone(), &[v(", ")]), v("2001, 2002"));
        assert_eq!(ok("joining", "x", &[v(",")]), v("x"));
        assert_eq!(
            call("joining", Value::List(vec![]), &[v(",")]).unwrap_err(),
            EvalError::NoValue
        );
        assert_eq!(ok("join", years, &[v("_")]), v("2001_2002"));
        assert_eq!(ok("join", list_of(&["a", "b"]), &[]), v("ab"));
        assert!(call("join", "x", &[]).is_err());
    }

    #[test]
    fn collection_accessors() {
        assert_eq!(ok("size", list_of(&["a", "b"]), &[]), Value::Int(2));
        assert_eq!(ok("size", "äb", &[]), Value::Int(2));
        assert_eq!(ok("length", "abc", &[]), Value::Int(3));
        assert!(call("size", 1, &[]).is_err());
        assert_eq!(ok("first", list_of(&["a", "b"]), &[]), v("a"));
        assert_eq!(ok("last", list_of(&["a", "b"]), &[]), v("b"));
        assert_eq!(
            call("first", Value::List(vec![]), &[]).unwrap_err(),
            EvalError::NoValue
        );
        assert_eq!(
            call("last", Value::List(vec![]), &[]).unwrap_err(),
            EvalError::NoValue
        );
        assert!(call("first", "a", &[]).is_err());
    }

    #[test]
    fn sort_and_unique() {
        assert_eq!(ok("sort", list_of(&["b", "a"]), &[]), list_of(&["a", "b"]));
        assert_eq!(
            ok("sort", Value::List(vec![10.into(), 9.into()]), &[]),
            Value::List(vec![9.into(), 10.into()])
        );
        assert_eq!(
            ok("sort", Value::List(vec![v("b"), 1.into()]), &[]),
            Value::List(vec![1.into(), v("b")])
        );
        assert_eq!(
            ok("unique", list_of(&["a", "b", "a"]), &[]),
            list_of(&["a", "b"])
        );
    }
}
