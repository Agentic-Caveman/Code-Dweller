//! Enabled-project filesystem watcher translated into the shared V2 mutation broker.

use crate::mutation::MutationBroker;
use flint_core::{MutationKind, MutationPath, MutationSourceClass, WorkspaceMutationEventV2};
use notify::event::{ModifyKind, RenameMode};
use notify::{Event, EventKind, RecommendedWatcher, RecursiveMode, Watcher};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use tokio::sync::mpsc;

const WATCHER_BUFFER: usize = 64;

pub struct SymbolWorkspaceWatcher {
    _watcher: RecommendedWatcher,
    events: mpsc::Receiver<notify::Result<Event>>,
    overflow: Arc<AtomicBool>,
    root: PathBuf,
    broker: Arc<MutationBroker>,
    operation: AtomicU64,
}

impl SymbolWorkspaceWatcher {
    /// Host-selected watcher. Constructing a shared semantic project does not start one.
    pub fn start(root: &Path, broker: Arc<MutationBroker>) -> Result<Self, notify::Error> {
        let (sender, events) = mpsc::channel(WATCHER_BUFFER);
        let overflow = Arc::new(AtomicBool::new(false));
        let callback_overflow = Arc::clone(&overflow);
        let mut watcher = notify::recommended_watcher(move |event| {
            if sender.try_send(event).is_err() {
                callback_overflow.store(true, Ordering::Release);
            }
        })?;
        watcher.watch(root, RecursiveMode::Recursive)?;
        Ok(Self {
            _watcher: watcher,
            events,
            overflow,
            root: root.to_path_buf(),
            broker,
            operation: AtomicU64::new(0),
        })
    }

    pub async fn next_event(&mut self) -> Option<WorkspaceMutationEventV2> {
        loop {
            if self.overflow.swap(false, Ordering::AcqRel) {
                return Some(self.publish(Vec::new(), false));
            }
            match self.events.recv().await? {
                Ok(event) => match translate(&self.root, event) {
                    Ok(paths) if !paths.is_empty() => return Some(self.publish(paths, true)),
                    Ok(_) => continue,
                    Err(()) => return Some(self.publish(Vec::new(), false)),
                },
                Err(_) => return Some(self.publish(Vec::new(), false)),
            }
        }
    }

    /// Explicitly translate a host-observed watcher gap (including platform
    /// overflow signals not represented as a normal notify event).
    pub fn coverage_lost(&self) -> WorkspaceMutationEventV2 {
        self.publish(Vec::new(), false)
    }

    fn publish(&self, paths: Vec<MutationPath>, complete: bool) -> WorkspaceMutationEventV2 {
        let operation = self.operation.fetch_add(1, Ordering::AcqRel) + 1;
        self.broker.publish(
            MutationSourceClass::Watcher,
            &format!("symbol-watcher-{operation}-"),
            if complete {
                paths
            } else {
                vec![MutationPath {
                    path: PathBuf::new(),
                    kind: MutationKind::CoverageLost,
                    before: None,
                    after: None,
                    renamed_from: None,
                }]
            },
            None,
            complete,
        )
    }
}

fn translate(root: &Path, event: Event) -> Result<Vec<MutationPath>, ()> {
    if matches!(event.kind, EventKind::Modify(ModifyKind::Name(RenameMode::Both)))
        && event.paths.len() == 2
    {
        return Ok(vec![MutationPath {
            path: relative(root, &event.paths[1])?,
            kind: MutationKind::Renamed,
            before: None,
            after: None,
            renamed_from: Some(relative(root, &event.paths[0])?),
        }]);
    }
    let kind = match event.kind {
        EventKind::Create(_) => MutationKind::Created,
        EventKind::Remove(_) => MutationKind::Removed,
        EventKind::Modify(_) => MutationKind::Modified,
        EventKind::Access(_) => return Ok(Vec::new()),
        EventKind::Other | EventKind::Any => return Err(()),
    };
    let mut paths = event
        .paths
        .iter()
        .map(|path| {
            Ok(MutationPath {
                path: relative(root, path)?,
                kind,
                before: None,
                after: None,
                renamed_from: None,
            })
        })
        .collect::<Result<Vec<_>, ()>>()?;
    paths.sort_by(|left, right| left.path.cmp(&right.path));
    paths.dedup_by(|left, right| left.path == right.path && left.kind == right.kind);
    Ok(paths)
}

fn relative(root: &Path, path: &Path) -> Result<PathBuf, ()> {
    let canonical = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
    canonical
        .strip_prefix(root)
        .map(Path::to_path_buf)
        .or_else(|_| {
            host_execution_form(&canonical)
                .strip_prefix(host_execution_form(root))
                .map(Path::to_path_buf)
        })
        .map_err(|_| ())
}

// Normalize the Windows verbatim namespace before comparing project-relative paths.
fn host_execution_form(path: &Path) -> PathBuf {
    if !cfg!(windows) { return path.to_path_buf(); }
    let raw = path.to_string_lossy();
    if let Some(rest) = raw.strip_prefix(r"\\?\UNC\") {
        return PathBuf::from(format!(r"\\{rest}"));
    }
    match raw.strip_prefix(r"\\?\") {
        Some(rest) => PathBuf::from(rest),
        None => path.to_path_buf(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_real_workspace_edit_publishes_the_exact_relative_path() {
        let root = tempfile::tempdir().unwrap();
        let canonical = root.path().canonicalize().unwrap();
        let broker = Arc::new(MutationBroker::new(crate::project::identity_for(&canonical)));
        let mut subscriber = broker.subscribe();
        let mut watcher = SymbolWorkspaceWatcher::start(&canonical, Arc::clone(&broker)).unwrap();
        let path = canonical.join("edit.ts");
        std::fs::write(&path, "export const value = 1;\n").unwrap();
        let event = tokio::time::timeout(std::time::Duration::from_secs(10), async {
            loop {
                let event = watcher.next_event().await.expect("watcher stream closed");
                if event.paths.iter().any(|entry| entry.path == Path::new("edit.ts")) {
                    return event;
                }
            }
        }).await.expect("filesystem edit did not reach the shared mutation broker");
        assert!(event.complete);
        assert_eq!(event.source_class, MutationSourceClass::Watcher);
        assert_eq!(*subscriber.try_recv().unwrap(), event);
    }
}
