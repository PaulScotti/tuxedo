use super::App;
use super::draft::prev_char_boundary;
use super::types::{AUTOCOMPLETE_CAP, EditField, Mode};
use crate::todo::{self, Task};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TokenKind {
    Context,
}

/// The `@context` token currently under the input cursor, if any.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ActiveToken<'a> {
    pub kind: TokenKind,
    pub prefix: &'a str,
    pub start: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AutocompleteTarget<'a> {
    pub kind: TokenKind,
    pub prefix: &'a str,
    pub replace_start: usize,
    pub replace_end: usize,
}

/// Find the context token at `cursor`. Plain words and `+word`
/// tokens deliberately do not trigger suggestions.
pub fn active_token(draft: &str, cursor: usize) -> Option<ActiveToken<'_>> {
    let cursor = cursor.min(draft.len());
    if cursor == 0 {
        return None;
    }
    let mut start = cursor;
    while start > 0 {
        let prev = prev_char_boundary(draft, start);
        let character = draft[prev..start].chars().next()?;
        if character.is_whitespace() {
            break;
        }
        start = prev;
    }
    if start >= cursor || draft.as_bytes()[start] != b'@' {
        return None;
    }
    Some(ActiveToken {
        kind: TokenKind::Context,
        prefix: &draft[start + 1..cursor],
        start,
    })
}

impl App {
    pub fn autocomplete_target(&self) -> Option<AutocompleteTarget<'_>> {
        if self.mode == Mode::Insert && self.edit_field() != EditField::Task {
            return None;
        }
        if self.mode == Mode::PromptContext {
            let text = self.draft.text();
            let cursor = self.draft.cursor().min(text.len());
            return Some(AutocompleteTarget {
                kind: TokenKind::Context,
                prefix: &text[..cursor],
                replace_start: 0,
                replace_end: text.len(),
            });
        }

        let token = active_token(self.draft.text(), self.draft.cursor())?;
        let after_sigil = &self.draft.text()[token.start + 1..];
        let end_offset = after_sigil
            .char_indices()
            .find(|(_, character)| character.is_whitespace())
            .map(|(index, _)| index)
            .unwrap_or(after_sigil.len());
        Some(AutocompleteTarget {
            kind: token.kind,
            prefix: token.prefix,
            replace_start: token.start + 1,
            replace_end: token.start + 1 + end_offset,
        })
    }

    pub fn autocomplete_visible(&self) -> bool {
        !self.draft.autocomplete_suppressed() && !self.autocomplete_matches().is_empty()
    }

    /// Context suggestions, prefix matches first and then contains matches.
    pub fn autocomplete_matches(&self) -> Vec<&str> {
        let Some(target) = self.autocomplete_target() else {
            return Vec::new();
        };
        let prefix = target.prefix.to_lowercase();
        let mut seen = std::collections::BTreeSet::new();
        for task in self.store.tasks() {
            for context in &task.contexts {
                seen.insert(context.as_str());
            }
        }
        let mut starts = Vec::new();
        let mut contains = Vec::new();
        for context in seen {
            let normalized = context.to_lowercase();
            if normalized.starts_with(&prefix) {
                starts.push(context);
            } else if !prefix.is_empty() && normalized.contains(&prefix) {
                contains.push(context);
            }
        }
        starts.extend(contains);
        starts.truncate(AUTOCOMPLETE_CAP);
        starts
    }

    pub fn autocomplete_step(&mut self, forward: bool) {
        let count = self.autocomplete_matches().len();
        self.draft.step_autocomplete(count, forward);
    }

    pub fn autocomplete_select(&mut self, index: usize) {
        let count = self.autocomplete_matches().len();
        self.draft.select_autocomplete(index, count);
    }

    pub fn preview_parse(&self) -> Option<Result<Task, todo::ParseError>> {
        let trimmed = self.draft.text().trim();
        if trimmed.is_empty() {
            return None;
        }
        Some(crate::inbox::finalize_line(trimmed, self.store.today()))
    }

    pub fn autocomplete_accept(&mut self) {
        let Some(target) = self.autocomplete_target() else {
            return;
        };
        let matches = self.autocomplete_matches();
        if matches.is_empty() {
            return;
        }
        let index = self.draft.autocomplete_index().min(matches.len() - 1);
        let chosen = matches[index].to_string();
        self.draft
            .replace_token(target.replace_start, target.replace_end, &chosen);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::test_support::build_app;

    #[test]
    fn only_context_tokens_are_active() {
        assert!(active_token("Call +legacy", 12).is_none());
        let token = active_token("Call @des", 9).expect("context token");
        assert_eq!(token.kind, TokenKind::Context);
        assert_eq!(token.prefix, "des");
    }

    #[test]
    fn context_matches_and_accept_replaces_whole_token() {
        let mut app = build_app("one @desk\ntwo @design\n");
        app.draft_set("Call @des extra".into());
        app.draft.force_cursor("Call @des".len());
        assert_eq!(app.autocomplete_matches(), vec!["design", "desk"]);
        app.autocomplete_step(true);
        app.autocomplete_accept();
        assert_eq!(app.draft.text(), "Call @desk extra");
    }

    #[test]
    fn prompt_context_uses_entire_draft() {
        let mut app = build_app("one @desk\n");
        app.mode = Mode::PromptContext;
        app.draft_set("des".into());
        assert_eq!(app.autocomplete_matches(), vec!["desk"]);
    }

    #[test]
    fn preview_parse_adds_creation_date() {
        let mut app = build_app("");
        app.draft_set("Buy milk".into());
        let parsed = app.preview_parse().expect("preview").expect("valid");
        assert_eq!(parsed.created_date.as_deref(), Some("2026-05-06"));
    }
}
