use std::path::PathBuf;
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use notify::{Event, EventKind, RecommendedWatcher, RecursiveMode, Watcher};

const DEBOUNCE: Duration = Duration::from_millis(200);

/// Watch the config directory so both direct writes and atomic rename-based
/// saves trigger a reload. Failure to install a watcher is non-fatal.
pub fn spawn(config_path: PathBuf) -> Option<mpsc::Receiver<()>> {
    let target = config_path.file_name()?.to_str()?.to_string();
    let dir = config_path.parent()?.to_path_buf();
    let (tx, rx) = mpsc::channel();
    let (event_tx, event_rx) = mpsc::channel();

    let mut watcher = RecommendedWatcher::new(
        move |result: notify::Result<Event>| {
            if let Ok(event) = result {
                let _ = event_tx.send(event);
            }
        },
        notify::Config::default(),
    )
    .ok()?;
    watcher.watch(&dir, RecursiveMode::NonRecursive).ok()?;

    thread::spawn(move || {
        let _watcher = watcher;
        let mut pending: Option<Instant> = None;
        loop {
            match event_rx.recv_timeout(DEBOUNCE) {
                Ok(event) if is_relevant(&event, &target) => pending = Some(Instant::now()),
                Ok(_) | Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
            }
            if pending.is_some_and(|since| since.elapsed() >= DEBOUNCE) {
                if tx.send(()).is_err() {
                    break;
                }
                pending = None;
            }
        }
    });
    Some(rx)
}

fn is_relevant(event: &Event, target: &str) -> bool {
    let matches_file = event
        .paths
        .iter()
        .any(|path| path.file_name().and_then(|name| name.to_str()) == Some(target));
    matches_file
        && matches!(
            event.kind,
            EventKind::Create(_) | EventKind::Modify(_) | EventKind::Remove(_)
        )
}
