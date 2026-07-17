use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Component, Path, PathBuf};

use crate::todo::{self, Task};

pub const DEFAULT_NOTES_SUBDIR: &str = "projects/tuxedo-tasks";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NoteTarget {
    pub rel: String,
    pub path: PathBuf,
    pub existed_in_task: bool,
}

#[derive(Debug)]
pub enum NoteError {
    InvalidPath(String),
    OutsideRoot,
    AlreadyExists(PathBuf),
    Io(io::Error),
}

impl std::fmt::Display for NoteError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidPath(reason) => write!(f, "invalid note path: {reason}"),
            Self::OutsideRoot => f.write_str("note path escapes notes_dir"),
            Self::AlreadyExists(path) => {
                write!(f, "note already exists: {}", path.display())
            }
            Self::Io(error) => write!(f, "{error}"),
        }
    }
}

impl std::error::Error for NoteError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(error) => Some(error),
            _ => None,
        }
    }
}

impl NoteError {
    pub fn is_not_found(&self) -> bool {
        matches!(self, Self::Io(error) if error.kind() == io::ErrorKind::NotFound)
    }
}

impl From<io::Error> for NoteError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

pub fn notes_dir_from_config(configured: Option<&str>) -> PathBuf {
    if let Some(value) = configured.map(str::trim).filter(|value| !value.is_empty()) {
        return expand_note_dir(value);
    }
    if let Some(value) = std::env::var_os("NOTES_DIR") {
        return PathBuf::from(value);
    }
    if let Some(home) = std::env::var_os("HOME") {
        return PathBuf::from(home).join("notes");
    }
    PathBuf::from("notes")
}

/// Resolve an attached note or choose an unused generated filename. Attached
/// paths must be relative and lexically contained before any filesystem call.
pub fn target_for_task(task: &Task, notes_dir: &Path) -> Result<NoteTarget, NoteError> {
    if let Some(rel) = task.notes.first() {
        let rel = normalize_relative(rel)?;
        return Ok(NoteTarget {
            path: notes_dir.join(&rel),
            rel: path_text(&rel),
            existed_in_task: true,
        });
    }

    let title = todo::body_only(&task.raw);
    let slug = slugify(if title.is_empty() { "task" } else { &title });
    let base = PathBuf::from(DEFAULT_NOTES_SUBDIR);
    for suffix in 1..=10_000usize {
        let filename = if suffix == 1 {
            format!("{slug}.md")
        } else {
            format!("{slug}-{suffix}.md")
        };
        let rel = base.join(filename);
        let path = notes_dir.join(&rel);
        match fs::symlink_metadata(&path) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                return Ok(NoteTarget {
                    rel: path_text(&rel),
                    path,
                    existed_in_task: false,
                });
            }
            Ok(_) => continue,
            Err(error) => return Err(error.into()),
        }
    }
    Err(NoteError::InvalidPath(
        "could not choose an unused generated filename".to_string(),
    ))
}

/// Turn a relative note path into a metadata token, quoting and escaping it
/// when needed.
pub fn token_for_rel(rel: &str) -> Result<String, NoteError> {
    let rel = normalize_relative(rel)?;
    todo::format_kv("note", &path_text(&rel))
        .ok_or_else(|| NoteError::InvalidPath("empty or control-character value".to_string()))
}

/// Return a canonical existing file only if its resolved path remains below
/// the canonical configured root. This rejects absolute/parent traversal and
/// symlinks that point outside the root.
pub fn safe_existing_path(notes_dir: &Path, target: &NoteTarget) -> Result<PathBuf, NoteError> {
    let root = fs::canonicalize(notes_dir)?;
    let path = fs::canonicalize(&target.path)?;
    if !path.starts_with(&root) {
        return Err(NoteError::OutsideRoot);
    }
    if !fs::metadata(&path)?.is_file() {
        return Err(NoteError::InvalidPath("target is not a file".to_string()));
    }
    Ok(path)
}

/// Create a new note without following parent symlinks outside `notes_dir` or
/// overwriting an existing target. Returns the canonical-safe path to edit.
pub fn create_note_file(
    notes_dir: &Path,
    target: &NoteTarget,
    contents: &str,
) -> Result<PathBuf, NoteError> {
    let rel = normalize_relative(&target.rel)?;
    let parent_rel = rel.parent().unwrap_or_else(|| Path::new(""));
    let canonical_root = ensure_root(notes_dir)?;
    let canonical_parent = ensure_safe_parent(&canonical_root, parent_rel)?;
    let filename = rel
        .file_name()
        .ok_or_else(|| NoteError::InvalidPath("missing filename".to_string()))?;
    let path = canonical_parent.join(filename);

    let mut file = match OpenOptions::new().write(true).create_new(true).open(&path) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
            return Err(NoteError::AlreadyExists(path));
        }
        Err(error) => return Err(error.into()),
    };
    if let Err(error) = file
        .write_all(contents.as_bytes())
        .and_then(|()| file.sync_all())
    {
        drop(file);
        let _ = fs::remove_file(&path);
        return Err(error.into());
    }
    Ok(path)
}

pub fn note_template(task: &Task) -> String {
    let title = todo::body_only(&task.raw);
    let title = if title.is_empty() { "Task" } else { &title };
    let mut out = String::new();
    out.push_str("# ");
    out.push_str(title);
    out.push_str("\n\n## Metadata\n\n");
    if let Some(priority) = task.priority {
        out.push_str(&format!("- Priority: {priority}\n"));
    }
    if let Some(created) = &task.created_date {
        out.push_str(&format!("- Created: {created}\n"));
    }
    if let Some(due) = &task.due {
        out.push_str(&format!("- Due: {due}\n"));
    }
    if !task.projects.is_empty() {
        out.push_str("- Projects: ");
        out.push_str(
            &task
                .projects
                .iter()
                .map(|project| format!("+{project}"))
                .collect::<Vec<_>>()
                .join(" "),
        );
        out.push('\n');
    }
    if !task.contexts.is_empty() {
        out.push_str("- Contexts: ");
        out.push_str(
            &task
                .contexts
                .iter()
                .map(|context| format!("@{context}"))
                .collect::<Vec<_>>()
                .join(" "),
        );
        out.push('\n');
    }
    for (key, label) in [("clickup", "ClickUp"), ("clickup_status", "ClickUp status")] {
        if let Some(value) = todo::kv_values(&task.raw, key).into_iter().next() {
            out.push_str(&format!("- {label}: {value}\n"));
        }
    }
    if let Some(url) = todo::tokens(&task.raw)
        .into_iter()
        .map(|token| token.raw)
        .find(|token| token.starts_with("http://") || token.starts_with("https://"))
    {
        out.push_str(&format!("- URL: {url}\n"));
    }
    out.push_str("\n## Task\n\n```todo.txt\n");
    out.push_str(&task.raw);
    out.push_str("\n```\n\n## My notes\n\n");
    out
}

fn expand_note_dir(value: &str) -> PathBuf {
    if value == "~"
        && let Some(home) = std::env::var_os("HOME")
    {
        return PathBuf::from(home);
    }
    if let Some(rest) = value.strip_prefix("~/")
        && let Some(home) = std::env::var_os("HOME")
    {
        return PathBuf::from(home).join(rest);
    }
    PathBuf::from(value)
}

fn normalize_relative(value: &str) -> Result<PathBuf, NoteError> {
    if value.is_empty() || value.len() > 4096 || value.chars().any(char::is_control) {
        return Err(NoteError::InvalidPath(
            "path is empty, too long, or contains control characters".to_string(),
        ));
    }
    let path = Path::new(value);
    if path.is_absolute() {
        return Err(NoteError::InvalidPath(
            "absolute paths are not allowed".to_string(),
        ));
    }
    let mut normalized = PathBuf::new();
    for component in path.components() {
        match component {
            Component::Normal(part) => normalized.push(part),
            Component::CurDir => {}
            Component::ParentDir => {
                return Err(NoteError::InvalidPath(
                    "parent traversal is not allowed".to_string(),
                ));
            }
            Component::RootDir | Component::Prefix(_) => {
                return Err(NoteError::InvalidPath(
                    "absolute paths are not allowed".to_string(),
                ));
            }
        }
    }
    if normalized.as_os_str().is_empty() || normalized.file_name().is_none() {
        return Err(NoteError::InvalidPath("missing filename".to_string()));
    }
    Ok(normalized)
}

fn ensure_root(notes_dir: &Path) -> Result<PathBuf, NoteError> {
    fs::create_dir_all(notes_dir)?;
    let root = fs::canonicalize(notes_dir)?;
    if !fs::metadata(&root)?.is_dir() {
        return Err(NoteError::InvalidPath(
            "notes_dir is not a directory".to_string(),
        ));
    }
    Ok(root)
}

/// Descend one component at a time. An existing symlink is canonicalized and
/// checked before the next directory can be created, preventing side effects
/// outside the root even when a hostile parent link is present.
fn ensure_safe_parent(root: &Path, rel: &Path) -> Result<PathBuf, NoteError> {
    let mut current = root.to_path_buf();
    for component in rel.components() {
        let Component::Normal(part) = component else {
            return Err(NoteError::InvalidPath(
                "invalid parent component".to_string(),
            ));
        };
        let candidate = current.join(part);
        match fs::symlink_metadata(&candidate) {
            Ok(_) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => fs::create_dir(&candidate)?,
            Err(error) => return Err(error.into()),
        }
        let resolved = fs::canonicalize(&candidate)?;
        if !resolved.starts_with(root) {
            return Err(NoteError::OutsideRoot);
        }
        if !fs::metadata(&resolved)?.is_dir() {
            return Err(NoteError::InvalidPath(
                "a parent component is not a directory".to_string(),
            ));
        }
        current = resolved;
    }
    Ok(current)
}

fn path_text(path: &Path) -> String {
    path.to_string_lossy().replace('\\', "/")
}

fn slugify(value: &str) -> String {
    let mut out = String::new();
    let mut last_dash = false;
    for ch in value.chars().map(fold_char) {
        if ch.is_ascii_alphanumeric() {
            if out.len() >= 80 {
                break;
            }
            out.push(ch.to_ascii_lowercase());
            last_dash = false;
        } else if !last_dash && !out.is_empty() {
            out.push('-');
            last_dash = true;
        }
    }
    let trimmed = out.trim_matches('-');
    if trimmed.is_empty() {
        "task".to_string()
    } else {
        trimmed.to_string()
    }
}

fn fold_char(ch: char) -> char {
    match ch {
        'á' | 'à' | 'ã' | 'â' | 'ä' | 'Á' | 'À' | 'Ã' | 'Â' | 'Ä' => 'a',
        'é' | 'è' | 'ê' | 'ë' | 'É' | 'È' | 'Ê' | 'Ë' => 'e',
        'í' | 'ì' | 'î' | 'ï' | 'Í' | 'Ì' | 'Î' | 'Ï' => 'i',
        'ó' | 'ò' | 'õ' | 'ô' | 'ö' | 'Ó' | 'Ò' | 'Õ' | 'Ô' | 'Ö' => 'o',
        'ú' | 'ù' | 'û' | 'ü' | 'Ú' | 'Ù' | 'Û' | 'Ü' => 'u',
        'ç' | 'Ç' => 'c',
        'ñ' | 'Ñ' => 'n',
        _ => ch,
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn temp_dir(label: &str) -> PathBuf {
        use std::sync::atomic::{AtomicUsize, Ordering};
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        std::env::temp_dir().join(format!(
            "tuxedo-note-{label}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ))
    }

    #[test]
    fn resolves_quoted_multiword_note_below_root() {
        let task = todo::parse_line(r#"Write brief note:"projects/Work Brief.md" +work"#).unwrap();
        let target = target_for_task(&task, Path::new("/notes")).unwrap();
        assert_eq!(target.rel, "projects/Work Brief.md");
        assert_eq!(target.path, Path::new("/notes/projects/Work Brief.md"));
        assert!(target.existed_in_task);
    }

    #[test]
    fn rejects_absolute_and_parent_paths() {
        for raw in [r#"Task note:"../outside.md""#, "Task note:/tmp/outside.md"] {
            let task = todo::parse_line(raw).unwrap();
            assert!(matches!(
                target_for_task(&task, Path::new("/notes")),
                Err(NoteError::InvalidPath(_))
            ));
        }
    }

    #[test]
    fn create_never_overwrites_an_existing_file() {
        let root = temp_dir("existing");
        fs::create_dir_all(&root).unwrap();
        let target = NoteTarget {
            rel: "note.md".to_string(),
            path: root.join("note.md"),
            existed_in_task: true,
        };
        fs::write(&target.path, "keep me").unwrap();
        assert!(matches!(
            create_note_file(&root, &target, "replacement"),
            Err(NoteError::AlreadyExists(_))
        ));
        assert_eq!(fs::read_to_string(&target.path).unwrap(), "keep me");
        let _ = fs::remove_dir_all(root);
    }

    #[cfg(unix)]
    #[test]
    fn parent_symlink_outside_root_is_rejected_without_creating_outside() {
        use std::os::unix::fs::symlink;
        let root = temp_dir("root");
        let outside = temp_dir("outside");
        fs::create_dir_all(&root).unwrap();
        fs::create_dir_all(&outside).unwrap();
        symlink(&outside, root.join("linked")).unwrap();
        let target = NoteTarget {
            rel: "linked/new/note.md".to_string(),
            path: root.join("linked/new/note.md"),
            existed_in_task: true,
        };
        assert!(matches!(
            create_note_file(&root, &target, "body"),
            Err(NoteError::OutsideRoot)
        ));
        assert!(!outside.join("new").exists());
        let _ = fs::remove_dir_all(root);
        let _ = fs::remove_dir_all(outside);
    }

    #[test]
    fn generated_names_avoid_existing_collision() {
        let root = temp_dir("collision");
        fs::create_dir_all(root.join(DEFAULT_NOTES_SUBDIR)).unwrap();
        fs::write(
            root.join(DEFAULT_NOTES_SUBDIR).join("write-brief.md"),
            "existing",
        )
        .unwrap();
        let task = todo::parse_line("Write brief +work").unwrap();
        let target = target_for_task(&task, &root).unwrap();
        assert!(target.rel.ends_with("write-brief-2.md"));
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn token_quotes_spaces_and_escapes_quotes() {
        let token = token_for_rel(r#"projects/My "Plan".md"#).unwrap();
        assert_eq!(token, r#"note:"projects/My \"Plan\".md""#);
        let task = todo::parse_line(&format!("Task {token}")).unwrap();
        assert_eq!(task.notes, vec![r#"projects/My "Plan".md"#]);
    }
}
