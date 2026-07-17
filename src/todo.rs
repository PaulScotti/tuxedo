use std::fmt::Write as _;
use std::ops::Range;
use std::path::Path;

/// Why a line couldn't be parsed into a `Task`. Only `Empty` exists today —
/// the parser is permissive enough that almost anything else produces a
/// (possibly weird) `Task`. Kept as an enum so we can add reasons later
/// without changing every call site.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ParseError {
    Empty,
}

impl std::fmt::Display for ParseError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            ParseError::Empty => "empty",
        })
    }
}

/// Why a `+project` / `@context` mutation was rejected. `Invalid` covers
/// names that would break tokenization (whitespace, sigils, colons); `Parse`
/// would fire only if a constructed line failed to re-parse, which the
/// validators ensure cannot happen.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TagError {
    Invalid,
    Parse(ParseError),
}

/// Why assigning a stable `uid:` token failed.
#[derive(Debug)]
pub enum UidError {
    Invalid,
    Random(getrandom::Error),
    Parse(ParseError),
}

impl std::fmt::Display for UidError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Invalid => f.write_str("invalid uid"),
            Self::Random(error) => write!(f, "uid generation failed: {error}"),
            Self::Parse(error) => write!(f, "{error}"),
        }
    }
}

impl std::error::Error for UidError {}

impl std::fmt::Display for TagError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            TagError::Invalid => f.write_str("invalid name"),
            TagError::Parse(e) => write!(f, "{}", e),
        }
    }
}

#[derive(Debug, Clone)]
pub struct Task {
    pub raw: String,
    pub done: bool,
    pub done_date: Option<String>,
    pub priority: Option<char>,
    pub created_date: Option<String>,
    pub projects: Vec<String>,
    pub contexts: Vec<String>,
    pub due: Option<String>,
    /// Raw value of the `rec:` tag if present, e.g. `"+1m"` or `"3b"`. Stored
    /// as the unparsed string so a malformed value round-trips intact through
    /// `serialize` — only the spawn-on-complete code path needs to parse it.
    pub rec: Option<String>,
    /// Raw value of the `l:` (length) tag if present, e.g. `"15m"` or
    /// `"1h"`. Stored unparsed so malformed values round-trip intact; callers
    /// that need scheduling use `length_minutes`.
    pub length: Option<String>,
    /// Raw value of the `t:` (threshold) tag if present, e.g. `"2026-08-01"`
    /// or `"-3d"`. Stored unparsed for round-trip integrity; the visibility
    /// filter parses it on demand via `crate::threshold`.
    pub threshold: Option<String>,
    /// Stable machine identity used by project plans and calendar sync.
    /// Kept as an ordinary todo.txt `uid:value` extension for compatibility.
    pub uid: Option<String>,
    /// Note paths attached with `note:path` or `note:"path with spaces"`.
    /// Values are decoded, while `raw` keeps the original spelling intact.
    pub notes: Vec<String>,
}

/// A whitespace-delimited todo.txt token. A complete quoted `key:"value"`
/// extension is represented as one token even when its value contains spaces.
/// Malformed or unterminated quotes deliberately fall back to ordinary words.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TodoToken<'a> {
    pub raw: &'a str,
    pub range: Range<usize>,
    pub key_value: Option<KeyValueToken<'a>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KeyValueToken<'a> {
    pub key: &'a str,
    /// The value without surrounding quotes, but before escape decoding.
    pub raw_value: &'a str,
    pub quoted: bool,
}

impl KeyValueToken<'_> {
    /// Decode the two escapes needed by quoted metadata. Unknown escapes are
    /// preserved literally so reading and re-rendering never loses data.
    pub fn value(&self) -> String {
        if !self.quoted {
            return self.raw_value.to_string();
        }
        let mut out = String::with_capacity(self.raw_value.len());
        let mut chars = self.raw_value.chars();
        while let Some(ch) = chars.next() {
            if ch != '\\' {
                out.push(ch);
                continue;
            }
            match chars.next() {
                Some(next @ ('\\' | '"')) => out.push(next),
                Some(next) => {
                    out.push('\\');
                    out.push(next);
                }
                None => out.push('\\'),
            }
        }
        out
    }
}

/// Tokenize todo.txt metadata without interpreting shell syntax. Only a
/// complete `key:"..."` whose closing quote is followed by whitespace/EOL
/// receives quoted-token semantics; this makes partial edits safe.
pub fn tokens(input: &str) -> Vec<TodoToken<'_>> {
    let mut out = Vec::new();
    let mut cursor = 0usize;
    while cursor < input.len() {
        cursor = skip_whitespace(input, cursor);
        if cursor == input.len() {
            break;
        }
        let start = cursor;

        let quoted_prefix = quoted_kv_prefix(input, start);
        if let Some((key_end, value_start)) = quoted_prefix
            && let Some((value_end, token_end)) = complete_quoted_value(input, value_start)
            && token_end_boundary(input, token_end)
            && value_end > value_start
        {
            out.push(TodoToken {
                raw: &input[start..token_end],
                range: start..token_end,
                key_value: Some(KeyValueToken {
                    key: &input[start..key_end],
                    raw_value: &input[value_start..value_end],
                    quoted: true,
                }),
            });
            cursor = token_end;
            continue;
        }

        let end = find_whitespace(input, start);
        let raw = &input[start..end];
        let key_value = if quoted_prefix.is_some() {
            // A token that began like quoted metadata but did not close
            // cleanly is plain text, never a partially accepted key/value.
            None
        } else {
            raw.split_once(':').and_then(|(key, value)| {
                (is_valid_key(key) && !value.is_empty()).then_some(KeyValueToken {
                    key,
                    raw_value: value,
                    quoted: false,
                })
            })
        };
        out.push(TodoToken {
            raw,
            range: start..end,
            key_value,
        });
        cursor = end;
    }
    out
}

fn skip_whitespace(input: &str, mut cursor: usize) -> usize {
    while cursor < input.len() {
        let ch = input[cursor..]
            .chars()
            .next()
            .expect("cursor is inside input");
        if !ch.is_whitespace() {
            break;
        }
        cursor += ch.len_utf8();
    }
    cursor
}

fn find_whitespace(input: &str, mut cursor: usize) -> usize {
    while cursor < input.len() {
        let ch = input[cursor..]
            .chars()
            .next()
            .expect("cursor is inside input");
        if ch.is_whitespace() {
            break;
        }
        cursor += ch.len_utf8();
    }
    cursor
}

fn quoted_kv_prefix(input: &str, start: usize) -> Option<(usize, usize)> {
    let bytes = input.as_bytes();
    let first = *bytes.get(start)?;
    if !first.is_ascii_alphabetic() {
        return None;
    }
    let mut cursor = start + 1;
    while bytes
        .get(cursor)
        .is_some_and(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
    {
        cursor += 1;
    }
    if bytes.get(cursor) != Some(&b':') || bytes.get(cursor + 1) != Some(&b'"') {
        return None;
    }
    Some((cursor, cursor + 2))
}

fn complete_quoted_value(input: &str, mut cursor: usize) -> Option<(usize, usize)> {
    let bytes = input.as_bytes();
    while cursor < bytes.len() {
        match bytes[cursor] {
            b'\\' => {
                // A trailing escape leaves the quote malformed. Otherwise the
                // escaped byte cannot terminate the value.
                cursor = cursor.checked_add(2)?;
                if cursor > bytes.len() {
                    return None;
                }
            }
            b'"' => return Some((cursor, cursor + 1)),
            _ => cursor += 1,
        }
    }
    None
}

fn token_end_boundary(input: &str, end: usize) -> bool {
    end == input.len() || input[end..].chars().next().is_some_and(char::is_whitespace)
}

/// Return every decoded value for `key`, in source order.
pub fn kv_values(input: &str, key: &str) -> Vec<String> {
    tokens(input)
        .into_iter()
        .filter_map(|token| {
            token
                .key_value
                .filter(|metadata| metadata.key == key)
                .map(|metadata| metadata.value())
        })
        .collect()
}

/// Format a metadata value so it remains one safely parseable token.
pub fn format_kv(key: &str, value: &str) -> Option<String> {
    if !is_valid_key(key) || value.is_empty() || value.chars().any(char::is_control) {
        return None;
    }
    if value.chars().any(char::is_whitespace) || value.contains('"') || value.contains('\\') {
        let escaped = value.replace('\\', "\\\\").replace('"', "\\\"");
        Some(format!(r#"{key}:"{escaped}""#))
    } else {
        Some(format!("{key}:{value}"))
    }
}

pub fn parse_line(raw: &str) -> Result<Task, ParseError> {
    let line = raw.trim();
    if line.is_empty() {
        return Err(ParseError::Empty);
    }
    let mut rest: &str = line;
    let mut done = false;
    let mut done_date: Option<String> = None;

    if let Some(stripped) = strip_prefix_x(rest) {
        done = true;
        rest = stripped;
        if let Some((date, after)) = take_iso_date_prefix(rest) {
            done_date = Some(date);
            rest = after;
        }
    }

    let mut priority: Option<char> = None;
    if let Some((c, after)) = take_priority_prefix(rest) {
        priority = Some(c);
        rest = after;
    }

    let mut created_date: Option<String> = None;
    if let Some((date, after)) = take_iso_date_prefix(rest) {
        created_date = Some(date);
        rest = after;
    }

    let projects = collect_tokens(rest, '+');
    let contexts = collect_tokens(rest, '@');
    let due = find_kv(rest, "due");
    let rec = find_kv(rest, "rec");
    let length = find_kv(rest, "l");
    let threshold = find_kv(rest, "t");
    let uid = find_kv(rest, "uid");
    let notes = kv_values(rest, "note");

    Ok(Task {
        raw: line.to_string(),
        done,
        done_date,
        priority,
        created_date,
        projects,
        contexts,
        due,
        rec,
        length,
        threshold,
        uid,
        notes,
    })
}

fn strip_prefix_x(s: &str) -> Option<&str> {
    let mut chars = s.chars();
    if chars.next()? == 'x' {
        let rest = chars.as_str();
        if rest.starts_with(' ') || rest.starts_with('\t') {
            return Some(rest.trim_start());
        }
    }
    None
}

/// Strip a leading `YYYY-MM-DD` token. Returns `(date_string, rest)` only if
/// the prefix is a *real* calendar date — `9999-99-99` and other invalid
/// month/day combos are rejected so they don't poison sort/grouping code that
/// later trusts the value.
fn take_iso_date_prefix(s: &str) -> Option<(String, &str)> {
    let candidate = s.get(..10)?;
    if chrono::NaiveDate::parse_from_str(candidate, "%Y-%m-%d").is_err() {
        return None;
    }
    if s.len() == 10 {
        return Some((candidate.to_string(), ""));
    }
    let bytes = s.as_bytes();
    if bytes[10] == b' ' || bytes[10] == b'\t' {
        return Some((candidate.to_string(), s[11..].trim_start()));
    }
    None
}

pub fn is_priority_char(c: char) -> bool {
    matches!(c, '1'..='9') || c.is_ascii_uppercase()
}

fn take_priority_prefix(s: &str) -> Option<(char, &str)> {
    let bytes = s.as_bytes();
    if bytes.len() >= 4
        && bytes[0] == b'('
        && is_priority_char(bytes[1] as char)
        && bytes[2] == b')'
        && (bytes[3] == b' ' || bytes[3] == b'\t')
    {
        return Some((bytes[1] as char, s[4..].trim_start()));
    }
    None
}

fn collect_tokens(s: &str, sigil: char) -> Vec<String> {
    let mut out = Vec::new();
    for token in tokens(s) {
        if let Some(rest) = token.raw.strip_prefix(sigil)
            && !rest.is_empty()
        {
            out.push(rest.to_string());
        }
    }
    out
}

/// Find the value of `key:value` for a specific key. Returns the first hit;
/// later duplicates are ignored.
fn find_kv(s: &str, key: &str) -> Option<String> {
    kv_values(s, key).into_iter().next()
}

fn is_valid_key(k: &str) -> bool {
    let mut chars = k.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    if !first.is_ascii_alphabetic() {
        return false;
    }
    chars.all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

pub fn parse_file(s: &str) -> Vec<Task> {
    s.lines().filter_map(|line| parse_line(line).ok()).collect()
}

pub fn serialize(tasks: &[Task]) -> String {
    let mut out = String::new();
    for t in tasks {
        out.push_str(&t.raw);
        out.push('\n');
    }
    out
}

/// Atomically write `body` to `path` (write to .tmp sibling, rename).
pub fn write_atomic(path: &Path, body: &str) -> std::io::Result<()> {
    let tmp = path.with_extension("tmp");
    std::fs::write(&tmp, body)?;
    std::fs::rename(&tmp, path)?;
    Ok(())
}

impl Task {
    /// Ensure this task has a stable `uid:` token, preserving an existing one.
    pub fn ensure_uid(&mut self) -> Result<String, UidError> {
        if let Some(uid) = &self.uid {
            return if is_valid_uid(uid) {
                Ok(uid.clone())
            } else {
                Err(UidError::Invalid)
            };
        }
        let uid = generate_uid()?;
        self.set_uid(&uid)?;
        Ok(uid)
    }

    /// Set the stable UID, replacing any existing `uid:` token in place.
    pub fn set_uid(&mut self, uid: &str) -> Result<bool, UidError> {
        if !is_valid_uid(uid) {
            return Err(UidError::Invalid);
        }
        if self.uid.as_deref() == Some(uid)
            && tokens(&self.raw)
                .into_iter()
                .filter(|token| kv_token_is(token, "uid"))
                .count()
                == 1
        {
            return Ok(false);
        }
        let mut tokens = crate::todo::tokens(&self.raw)
            .into_iter()
            .map(|token| token.raw.to_string())
            .collect::<Vec<_>>();
        if let Some(position) = tokens
            .iter()
            .position(|token| kv_raw_token_is(token, "uid"))
        {
            tokens[position] = format!("uid:{uid}");
            let mut seen = false;
            tokens.retain(|token| {
                if !kv_raw_token_is(token, "uid") {
                    return true;
                }
                if seen {
                    false
                } else {
                    seen = true;
                    true
                }
            });
        } else {
            tokens.push(format!("uid:{uid}"));
        }
        self.replace_from_raw(&tokens.join(" "))
            .map_err(UidError::Parse)?;
        Ok(true)
    }

    /// Duration in minutes for scheduling. Missing or malformed `l:` values
    /// fall back to 30 minutes so existing tasks get a predictable default.
    pub fn length_minutes(&self) -> u32 {
        self.length
            .as_deref()
            .and_then(parse_length_minutes)
            .unwrap_or(DEFAULT_LENGTH_MINUTES)
    }

    /// Mark this task complete as of `today`. No-op if already done.
    /// The serialized line follows todo.txt convention: `x DONE CREATED BODY`,
    /// where `BODY` has had any leading priority/created-date stripped. If the
    /// task carried no creation date, `today` is used so the line stays well-
    /// formed.
    pub fn mark_done(&mut self, today: &str) -> Result<(), ParseError> {
        if self.done {
            return Ok(());
        }
        let created = self
            .created_date
            .clone()
            .unwrap_or_else(|| today.to_string());
        let body = body_after_priority(&self.raw);
        let new_raw = format!("x {today} {created} {body}");
        self.replace_from_raw(&new_raw)
    }

    /// Reverse `mark_done`: drop the leading `x ` and the done-date token.
    /// Priority that was stripped at completion time is not recovered — the
    /// user can re-set it after un-archiving.
    pub fn unmark_done(&mut self) -> Result<(), ParseError> {
        if !self.done {
            return Ok(());
        }
        let after_x = self.raw.strip_prefix("x ").unwrap_or(&self.raw);
        let body = if self.done_date.is_some() {
            // mark_done emits "x DONE_DATE CREATED BODY". Drop the 10-char
            // date plus its trailing space.
            let bytes = after_x.as_bytes();
            if bytes.len() >= 11 && (bytes[10] == b' ' || bytes[10] == b'\t') {
                after_x[11..].trim_start().to_string()
            } else {
                after_x.to_string()
            }
        } else {
            after_x.to_string()
        };
        self.replace_from_raw(&body)
    }

    /// Set or clear this task's priority. The priority byte is replaced in
    /// place at the start of the line; nothing else changes.
    pub fn set_priority(&mut self, priority: Option<char>) -> Result<(), ParseError> {
        let body = strip_priority(&self.raw);
        let new_raw = match priority {
            Some(p) => format!("({p}) {body}"),
            None => body.to_string(),
        };
        self.replace_from_raw(&new_raw)
    }

    /// Cycle priority A → B → C → none → A. Returns the new value (for the
    /// caller to flash). Behaves like `set_priority` w.r.t. the line format.
    pub fn cycle_priority(&mut self) -> Result<Option<char>, ParseError> {
        let next = match self.priority {
            None => Some('A'),
            Some('A') => Some('B'),
            Some('B') => Some('C'),
            Some(_) => None,
        };
        self.set_priority(next)?;
        Ok(next)
    }

    /// Append `+name` to the line. Returns `Ok(true)` if added, `Ok(false)`
    /// if the project was already present.
    pub fn add_project(&mut self, name: &str) -> Result<bool, TagError> {
        self.add_tag(name, '+', |t| &t.projects)
    }

    /// Append `@name` to the line. Returns `Ok(true)` if added, `Ok(false)`
    /// if the context was already present.
    pub fn add_context(&mut self, name: &str) -> Result<bool, TagError> {
        self.add_tag(name, '@', |t| &t.contexts)
    }

    /// Remove every `@name` token from the line. Returns `Ok(true)` if any
    /// was removed, `Ok(false)` if the context was absent.
    pub fn remove_context(&mut self, name: &str) -> Result<bool, TagError> {
        if !is_valid_tag_name(name) {
            return Err(TagError::Invalid);
        }
        if !self.contexts.iter().any(|c| c == name) {
            return Ok(false);
        }
        let needle = format!("@{name}");
        let new_raw = tokens(&self.raw)
            .into_iter()
            .map(|token| token.raw)
            .filter(|tok| *tok != needle)
            .collect::<Vec<_>>()
            .join(" ");
        self.replace_from_raw(&new_raw).map_err(TagError::Parse)?;
        Ok(true)
    }

    fn add_tag(
        &mut self,
        name: &str,
        sigil: char,
        existing: impl Fn(&Task) -> &Vec<String>,
    ) -> Result<bool, TagError> {
        if !is_valid_tag_name(name) {
            return Err(TagError::Invalid);
        }
        if existing(self).iter().any(|x| x == name) {
            return Ok(false);
        }
        let new_raw = format!("{} {sigil}{name}", self.raw.trim_end());
        self.replace_from_raw(&new_raw).map_err(TagError::Parse)?;
        Ok(true)
    }

    /// Re-parse `raw` and overwrite self. Only mutates on success, so a
    /// failed parse leaves the task untouched.
    fn replace_from_raw(&mut self, raw: &str) -> Result<(), ParseError> {
        *self = parse_line(raw)?;
        Ok(())
    }
}

pub const DEFAULT_LENGTH_MINUTES: u32 = 30;

/// Parse the value portion of an `l:` tag into minutes. Accepted examples:
/// `15m`, `30min`, `1h`, `2hours`, `1h15m`. Returns `None` for zero, missing
/// units, or malformed values.
pub fn parse_length_minutes(raw: &str) -> Option<u32> {
    let raw = raw.trim().to_ascii_lowercase();
    if raw.is_empty() {
        return None;
    }

    let bytes = raw.as_bytes();
    let mut total = 0u32;
    let mut pos = 0usize;
    let mut saw_component = false;

    while pos < bytes.len() {
        let number_start = pos;
        while pos < bytes.len() && bytes[pos].is_ascii_digit() {
            pos += 1;
        }
        if number_start == pos {
            return None;
        }

        let n: u32 = raw[number_start..pos].parse().ok()?;
        let unit_start = pos;
        while pos < bytes.len() && bytes[pos].is_ascii_alphabetic() {
            pos += 1;
        }
        if unit_start == pos {
            return None;
        }

        let minutes = match &raw[unit_start..pos] {
            "m" | "min" | "mins" | "minute" | "minutes" => n,
            "h" | "hr" | "hrs" | "hour" | "hours" => n.checked_mul(60)?,
            _ => return None,
        };
        total = total.checked_add(minutes)?;
        saw_component = true;
    }

    (saw_component && total > 0).then_some(total)
}

/// True if `s` begins with a priority token such as `(A) ` or `(1) `.
pub fn starts_with_priority(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() >= 4 && b[0] == b'(' && is_priority_char(b[1] as char) && b[2] == b')' && b[3] == b' '
}

/// True if `s` begins with a `YYYY-MM-DD` token (followed by EOL or whitespace
/// is not required here — callers use this as a hint, not a tokenizer).
pub fn starts_with_iso_date(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() >= 10
        && b[0].is_ascii_digit()
        && b[1].is_ascii_digit()
        && b[2].is_ascii_digit()
        && b[3].is_ascii_digit()
        && b[4] == b'-'
        && b[5].is_ascii_digit()
        && b[6].is_ascii_digit()
        && b[7] == b'-'
        && b[8].is_ascii_digit()
        && b[9].is_ascii_digit()
}

/// Strip a leading `(X) ` priority token if present, otherwise return the
/// input unchanged.
pub fn strip_priority(raw: &str) -> &str {
    let b = raw.as_bytes();
    if b.len() >= 4
        && b[0] == b'('
        && is_priority_char(b[1] as char)
        && b[2] == b')'
        && b[3] == b' '
    {
        return &raw[4..];
    }
    raw
}

/// A project/context name is valid if non-empty and contains no characters
/// that would break the todo.txt tokenization: whitespace splits a tag in
/// half, and `+`/`@`/`:` collide with the format's own sigils.
pub fn is_valid_tag_name(name: &str) -> bool {
    !name.is_empty()
        && name
            .chars()
            .all(|c| !c.is_whitespace() && c != '+' && c != '@' && c != ':')
}

/// Stable task UIDs are intentionally conservative todo.txt token values.
pub fn is_valid_uid(uid: &str) -> bool {
    !uid.is_empty()
        && uid.len() <= 128
        && uid
            .chars()
            .all(|character| character.is_ascii_alphanumeric() || matches!(character, '_' | '-'))
}

/// Generate a cryptographically random 128-bit lowercase-hex task UID.
pub fn generate_uid() -> Result<String, UidError> {
    let mut bytes = [0u8; 16];
    getrandom::getrandom(&mut bytes).map_err(UidError::Random)?;
    let mut uid = String::with_capacity(32);
    for byte in bytes {
        let _ = write!(uid, "{byte:02x}");
    }
    Ok(uid)
}

fn kv_token_is(token: &TodoToken<'_>, key: &str) -> bool {
    token.key_value.is_some_and(|metadata| metadata.key == key)
}

fn kv_raw_token_is(token: &str, key: &str) -> bool {
    tokens(token)
        .first()
        .is_some_and(|token| token.raw.len() == token.range.end && kv_token_is(token, key))
}

pub fn body_after_priority(raw: &str) -> &str {
    let mut s = raw;
    if let Some(stripped) = strip_prefix_x(s) {
        s = stripped;
        if let Some((_, after)) = take_iso_date_prefix(s) {
            s = after;
        }
    }
    if let Some((_, after)) = take_priority_prefix(s) {
        s = after;
    }
    if let Some((_, after)) = take_iso_date_prefix(s) {
        s = after;
    }
    s
}

/// Description text only: strip the leading `x `, done/created dates, and
/// priority via `body_after_priority`, then drop every `+project`,
/// `@context`, and `key:value` token from what remains. Whitespace between
/// surviving words collapses to single spaces. Returns an owned `String`
/// because we're filtering tokens, not slicing a prefix.
pub fn body_only(raw: &str) -> String {
    tokens(body_after_priority(raw))
        .into_iter()
        .filter(|token| !is_meta_token(token))
        .map(|token| token.raw)
        .collect::<Vec<_>>()
        .join(" ")
}

fn is_meta_token(token: &TodoToken<'_>) -> bool {
    let tok = token.raw;
    if let Some(rest) = tok.strip_prefix('+')
        && !rest.is_empty()
    {
        return true;
    }
    if let Some(rest) = tok.strip_prefix('@')
        && !rest.is_empty()
    {
        return true;
    }
    token.key_value.is_some()
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn parse_line_empty_returns_err() {
        assert!(matches!(parse_line(""), Err(ParseError::Empty)));
        assert!(matches!(parse_line("   "), Err(ParseError::Empty)));
        assert!(matches!(parse_line("\n"), Err(ParseError::Empty)));
    }

    #[test]
    fn parse_line_simple_input_returns_ok() {
        assert!(parse_line("Hello").is_ok());
    }

    #[test]
    fn quoted_metadata_is_one_token_and_decodes_escapes() {
        let raw = r#"Task note:"projects/My \"Plan\".md" +work"#;
        let parsed = parse_line(raw).unwrap();
        assert_eq!(parsed.notes, vec![r#"projects/My "Plan".md"#]);
        assert_eq!(parsed.projects, vec!["work"]);
        assert_eq!(tokens(raw).len(), 3);
        assert_eq!(body_only(raw), "Task");
    }

    #[test]
    fn quoted_metadata_does_not_leak_embedded_tags() {
        let parsed = parse_line(r#"Task note:"folder/+private @hidden.md" +public @desk"#).unwrap();
        assert_eq!(parsed.projects, vec!["public"]);
        assert_eq!(parsed.contexts, vec!["desk"]);
        assert_eq!(parsed.notes, vec!["folder/+private @hidden.md"]);
    }

    #[test]
    fn malformed_quotes_remain_plain_text() {
        for raw in [
            r#"Task note:"unterminated path"#,
            r#"Task note:"closed"junk +work"#,
            r#"Task note:"" +work"#,
        ] {
            let parsed = parse_line(raw).unwrap();
            assert!(parsed.notes.is_empty(), "{raw}");
            assert!(body_only(raw).contains("note:"), "{raw}");
        }
    }

    #[test]
    fn multiple_quoted_values_and_unicode_whitespace_parse() {
        let raw = "Task\u{2003}note:\"one two.md\" note:three.md";
        let parsed = parse_line(raw).unwrap();
        assert_eq!(parsed.notes, vec!["one two.md", "three.md"]);
    }

    #[test]
    fn uid_and_context_mutations_ignore_text_inside_quoted_metadata() {
        let mut task = parse_line(r#"Task note:"uid:fake @desk.md" @desk uid:real"#).unwrap();
        task.set_uid("new").unwrap();
        assert!(task.raw.contains(r#"note:"uid:fake @desk.md""#));
        assert_eq!(task.uid.as_deref(), Some("new"));
        task.remove_context("desk").unwrap();
        assert!(task.raw.contains(r#"note:"uid:fake @desk.md""#));
        assert!(task.contexts.is_empty());
    }

    #[test]
    fn parse_error_displays_human_message() {
        assert_eq!(format!("{}", ParseError::Empty), "empty");
    }

    #[test]
    fn parses_line_starting_with_non_ascii_after_single_byte() {
        // Regression: `take_iso_date_prefix` used byte indexing (`&s[..10]`)
        // after a byte-length check, which panicked when byte 10 fell inside
        // a multi-byte UTF-8 character. Triggered by tasks like the one
        // below, where '2' is 1 byte and the following Cyrillic chars are
        // 2 bytes each, putting byte 10 inside 'с'.
        let t = parse_line("2Написать задачи на день due:2026-05-11 rec:+1d").unwrap();
        assert_eq!(t.created_date, None);
        assert_eq!(t.due.as_deref(), Some("2026-05-11"));
        assert_eq!(t.rec.as_deref(), Some("+1d"));
    }

    #[test]
    fn rejects_invalid_calendar_dates() {
        // `9999-99-99` is well-formed lexically but not a real date —
        // earlier versions accepted it and let the bogus value flow into
        // sort/grouping code as a string. The parser now refuses.
        let t = parse_line("9999-99-99 not a date").unwrap();
        assert_eq!(t.created_date, None);
        assert!(t.raw.starts_with("9999-99-99"));
    }

    #[test]
    fn parses_priority_and_dates() {
        let t = parse_line("(A) 2026-04-28 Call dentist @phone +health due:2026-05-08").unwrap();
        assert_eq!(t.priority, Some('A'));
        assert_eq!(t.created_date.as_deref(), Some("2026-04-28"));
        assert_eq!(t.due.as_deref(), Some("2026-05-08"));
        assert_eq!(t.projects, vec!["health"]);
        assert_eq!(t.contexts, vec!["phone"]);
        assert!(!t.done);
        assert_eq!(t.rec, None);
    }

    #[test]
    fn parses_numeric_priority() {
        let t = parse_line("(1) 2026-04-28 Call dentist").unwrap();
        assert_eq!(t.priority, Some('1'));
        assert_eq!(t.created_date.as_deref(), Some("2026-04-28"));
        assert_eq!(body_after_priority(&t.raw), "Call dentist");
    }

    #[test]
    fn parses_rec_tag() {
        let t = parse_line("2026-05-09 Pay rent due:2026-05-15 rec:+1m").unwrap();
        assert_eq!(t.rec.as_deref(), Some("+1m"));
        assert_eq!(t.due.as_deref(), Some("2026-05-15"));
    }

    #[test]
    fn parses_length_tag_and_duration_minutes() {
        let t = parse_line("Write proposal due:2026-06-24 l:1h").unwrap();
        assert_eq!(t.length.as_deref(), Some("1h"));
        assert_eq!(t.length_minutes(), 60);

        let t = parse_line("Send followup due:2026-06-24 l:15m").unwrap();
        assert_eq!(t.length.as_deref(), Some("15m"));
        assert_eq!(t.length_minutes(), 15);

        let t = parse_line("Make lunch due:2026-06-28 l:1h15m").unwrap();
        assert_eq!(t.length.as_deref(), Some("1h15m"));
        assert_eq!(t.length_minutes(), 75);
    }

    #[test]
    fn length_defaults_to_thirty_minutes() {
        let missing = parse_line("Write proposal due:2026-06-24").unwrap();
        assert_eq!(missing.length, None);
        assert_eq!(missing.length_minutes(), DEFAULT_LENGTH_MINUTES);

        let malformed = parse_line("Write proposal due:2026-06-24 l:soon").unwrap();
        assert_eq!(malformed.length.as_deref(), Some("soon"));
        assert_eq!(malformed.length_minutes(), DEFAULT_LENGTH_MINUTES);
    }

    #[test]
    fn parses_length_units() {
        assert_eq!(parse_length_minutes("30m"), Some(30));
        assert_eq!(parse_length_minutes("30min"), Some(30));
        assert_eq!(parse_length_minutes("2hours"), Some(120));
        assert_eq!(parse_length_minutes("1h15m"), Some(75));
        assert_eq!(parse_length_minutes("1h15min"), Some(75));
        assert_eq!(parse_length_minutes("2hours30minutes"), Some(150));
        assert_eq!(parse_length_minutes("0m"), None);
        assert_eq!(parse_length_minutes("0h0m"), None);
        assert_eq!(parse_length_minutes("30"), None);
        assert_eq!(parse_length_minutes("1h15"), None);
    }

    #[test]
    fn parses_and_assigns_stable_uid() {
        let mut task = parse_line("Call dentist uid:abc-123 +health").unwrap();
        assert_eq!(task.uid.as_deref(), Some("abc-123"));
        assert!(!task.set_uid("abc-123").unwrap());
        assert!(task.set_uid("replacement_2").unwrap());
        assert_eq!(task.uid.as_deref(), Some("replacement_2"));
        assert_eq!(task.raw.matches("uid:").count(), 1);
        assert!(matches!(task.set_uid("two words"), Err(UidError::Invalid)));

        let mut duplicate = parse_line("Call uid:same uid:stale").unwrap();
        assert!(duplicate.set_uid("same").unwrap());
        assert_eq!(duplicate.raw.matches("uid:").count(), 1);
    }

    #[test]
    fn generated_uid_is_valid_and_ensure_preserves_it() {
        let mut task = parse_line("Call dentist").unwrap();
        let uid = task.ensure_uid().unwrap();
        assert_eq!(uid.len(), 32);
        assert!(is_valid_uid(&uid));
        assert_eq!(task.ensure_uid().unwrap(), uid);
        assert_eq!(task.raw.matches("uid:").count(), 1);
    }

    #[test]
    fn parses_absolute_threshold_tag() {
        let t = parse_line("2026-04-01 Renew passport t:2026-08-01 +personal").unwrap();
        assert_eq!(t.threshold.as_deref(), Some("2026-08-01"));
    }

    #[test]
    fn parses_relative_threshold_tag() {
        let t = parse_line("Pay rent due:2026-06-01 t:-3d +finance").unwrap();
        assert_eq!(t.threshold.as_deref(), Some("-3d"));
        assert_eq!(t.due.as_deref(), Some("2026-06-01"));
    }

    #[test]
    fn body_only_strips_threshold_token() {
        // The "no chip" rendering choice relies on body_only filtering `t:`
        // out via is_meta_token. Asserting it here so a future change to
        // is_valid_key can't regress this without an explicit test failure.
        assert_eq!(
            body_only("2026-04-01 Renew passport t:2026-08-01 +personal"),
            "Renew passport",
        );
        assert_eq!(
            body_only("Pay rent due:2026-06-01 t:-3d +finance"),
            "Pay rent",
        );
    }

    #[test]
    fn parses_completed() {
        let t = parse_line("x 2026-05-05 2026-05-01 Submit expense report +work @laptop").unwrap();
        assert!(t.done);
        assert_eq!(t.done_date.as_deref(), Some("2026-05-05"));
        assert_eq!(t.created_date.as_deref(), Some("2026-05-01"));
        assert_eq!(t.projects, vec!["work"]);
    }

    #[test]
    fn parses_all_sample_lines() {
        let parsed = parse_file(crate::sample::TODO_RAW);
        assert_eq!(parsed.len(), 19);
        let done = parsed.iter().filter(|t| t.done).count();
        assert_eq!(done, 3);
        let with_due = parsed.iter().filter(|t| t.due.is_some()).count();
        assert_eq!(with_due, 7);
        let with_rec = parsed.iter().filter(|t| t.rec.is_some()).count();
        assert_eq!(with_rec, 1);
        let with_threshold = parsed.iter().filter(|t| t.threshold.is_some()).count();
        assert_eq!(with_threshold, 1);
        let with_length = parsed.iter().filter(|t| t.length.is_some()).count();
        assert_eq!(with_length, 0);
    }

    #[test]
    fn body_strips_metadata() {
        let raw = "(A) 2026-05-01 Hello world";
        assert_eq!(body_after_priority(raw), "Hello world");
        let raw2 = "x 2026-05-05 2026-05-01 Hello world";
        assert_eq!(body_after_priority(raw2), "Hello world");
    }

    #[test]
    fn body_only_drops_tags_and_kv_pairs() {
        // Plain description survives unchanged.
        assert_eq!(body_only("Hello world"), "Hello world");
        // Priority + creation date prefix are stripped, +project / @context /
        // due:... are filtered out, words collapse to single spaces.
        assert_eq!(
            body_only("(A) 2026-04-28 Call dentist @phone +health due:2026-05-08"),
            "Call dentist",
        );
        // Completed lines lose `x` + done date + creation date as well.
        assert_eq!(
            body_only("x 2026-05-05 2026-05-01 Submit expense report +work @laptop"),
            "Submit expense report",
        );
        // Sigils inside a word (not at the start of a token) are not tags
        // and must be preserved.
        assert_eq!(body_only("email a+b@example.com"), "email a+b@example.com");
        // Lone sigils with no name are not valid tags either.
        assert_eq!(body_only("type @ then context"), "type @ then context");
        // Unknown key:value tokens still drop — todo.txt treats any
        // alphanumeric `key:value` as an extension, so we mirror that.
        assert_eq!(body_only("backup id:abc-123 nightly"), "backup nightly");
    }

    #[test]
    fn round_trip_preserves_raw() {
        let parsed = parse_file(crate::sample::TODO_RAW);
        let serialized = serialize(&parsed);
        let reparsed = parse_file(&serialized);
        assert_eq!(parsed.len(), reparsed.len());
        for (a, b) in parsed.iter().zip(reparsed.iter()) {
            assert_eq!(a.raw, b.raw);
        }
    }
}
