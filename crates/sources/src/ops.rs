//! The operations queue: every install, update and uninstall the user (or
//! a schedule) starts, with its state, progress and log, so the UI can show
//! what is waiting, what runs, and what failed and can be retried.
//!
//! This module only keeps the state; the engine runs the work. Installers
//! run one at a time (the engine holds one lock for them), so "queued" means
//! waiting for that lock.

use am_core::source::InstallOptions;
use am_core::{GithubBinding, SourceKind, UpdatePolicy};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Lines of output kept per operation.
const LOG_LINES: usize = 400;
/// Finished operations kept in the list.
const KEEP_FINISHED: usize = 50;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OpKind {
    Install,
    Update,
    Uninstall,
}

impl OpKind {
    pub fn label(self) -> &'static str {
        match self {
            OpKind::Install => "Install",
            OpKind::Update => "Update",
            OpKind::Uninstall => "Uninstall",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OpState {
    Queued,
    Running,
    Done,
    Failed,
    Cancelled,
}

impl OpState {
    pub fn is_active(self) -> bool {
        matches!(self, OpState::Queued | OpState::Running)
    }
}

/// What to run again when the user presses Retry.
#[derive(Clone, Debug, PartialEq)]
pub enum Retry {
    Update {
        fingerprint: String,
    },
    Uninstall {
        fingerprint: String,
    },
    Install {
        kind: SourceKind,
        id: String,
        name: String,
        options: InstallOptions,
    },
    InstallGithub(GithubInstall),
    /// A GitHub app of a list whose release could not be looked up.
    InstallListApp(am_core::lists::ListApp),
}

/// An app to install from GitHub, as the install dialog set it up: the
/// binding carries the asset pattern, method, folder and shortcut choices.
#[derive(Clone, Debug, PartialEq)]
pub struct GithubInstall {
    pub name: String,
    pub binding: GithubBinding,
    pub policy: UpdatePolicy,
}

#[derive(Clone, Debug)]
pub struct Operation {
    pub id: u64,
    /// The app's fingerprint, or `install:<source>:<id>` for an app that is
    /// not installed yet. Progress events are matched by this key.
    pub key: String,
    pub name: String,
    pub kind: OpKind,
    pub state: OpState,
    /// The latest progress line, or the result once finished.
    pub message: String,
    pub fraction: Option<f32>,
    pub log: Vec<String>,
    /// Whether Cancel can stop it now: queued work always can, running work
    /// only while nothing has been changed on the PC yet (downloading).
    pub cancellable: bool,
    pub retry: Retry,
    started: Option<Instant>,
    pub elapsed: Option<Duration>,
}

/// What a progress line changed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Change {
    None,
    /// Only numbers moved ("1.2 of 9 MB" → "1.3 of 9 MB").
    Progress,
    /// A new step began ("Downloading…" → "Extracting…").
    Step,
}

/// Raised by work that stopped because the user cancelled it.
#[derive(Debug)]
pub struct Cancelled;

impl std::fmt::Display for Cancelled {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("cancelled")
    }
}

impl std::error::Error for Cancelled {}

pub fn is_cancelled(e: &anyhow::Error) -> bool {
    e.downcast_ref::<Cancelled>().is_some()
}

#[derive(Default)]
struct Inner {
    next: u64,
    list: Vec<Operation>,
    cancels: HashMap<u64, Arc<tokio::sync::Notify>>,
}

#[derive(Default)]
pub struct Ops {
    inner: Mutex<Inner>,
}

impl Ops {
    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.lock().expect("ops lock")
    }

    /// Adds a queued operation, or returns the active one for the same key
    /// so asking twice does not run the work twice.
    pub fn queue(&self, key: &str, name: &str, kind: OpKind, retry: Retry) -> u64 {
        let mut inner = self.lock();
        if let Some(op) = inner.list.iter().find(|o| o.key == key && o.state.is_active()) {
            return op.id;
        }
        inner.next += 1;
        let id = inner.next;
        inner.list.push(Operation {
            id,
            key: key.to_string(),
            name: name.to_string(),
            kind,
            state: OpState::Queued,
            message: "Waiting…".into(),
            fraction: None,
            log: Vec::new(),
            cancellable: true,
            retry,
            started: None,
            elapsed: None,
        });
        inner.cancels.insert(id, Arc::new(tokio::sync::Notify::new()));
        id
    }

    /// The queued or running operation for a key.
    pub fn active(&self, key: &str) -> Option<u64> {
        self.lock().list.iter().find(|o| o.key == key && o.state.is_active()).map(|o| o.id)
    }

    /// Whether an operation still waits to run (not cancelled meanwhile).
    pub fn is_queued(&self, id: u64) -> bool {
        self.lock().list.iter().any(|o| o.id == id && o.state == OpState::Queued)
    }

    /// Marks an operation as running; false when it was cancelled (or has
    /// already finished) and the work must be skipped.
    pub fn start(&self, id: u64) -> bool {
        let mut inner = self.lock();
        let Some(op) = inner.list.iter_mut().find(|o| o.id == id) else { return false };
        if op.state != OpState::Queued {
            return false;
        }
        op.state = OpState::Running;
        op.cancellable = false;
        op.started = Some(Instant::now());
        true
    }

    /// Records a progress line for the active operation of `key` and says
    /// what changed.
    pub fn progress(&self, key: &str, message: &str, fraction: Option<f32>) -> Change {
        let mut inner = self.lock();
        let Some(op) = inner.list.iter_mut().find(|o| o.key == key && o.state.is_active()) else {
            return Change::None;
        };
        let change = if shape(&op.message) != shape(message) {
            Change::Step
        } else if op.message != message || op.fraction != fraction {
            Change::Progress
        } else {
            Change::None
        };
        if !message.is_empty() {
            match op.log.last_mut() {
                // "Downloading x (1.2 of 9 MB)" replaces "(1.1 of 9 MB)":
                // a line that differs only in numbers is the same step.
                Some(last) if shape(last) == shape(message) => *last = message.to_string(),
                _ => {
                    op.log.push(message.to_string());
                    if op.log.len() > LOG_LINES {
                        op.log.remove(0);
                    }
                }
            }
        }
        op.message = message.to_string();
        op.fraction = fraction;
        change
    }

    /// Lets Cancel stop a running operation (downloads) or not (installers).
    pub fn set_cancellable(&self, id: u64, cancellable: bool) {
        if let Some(op) = self.lock().list.iter_mut().find(|o| o.id == id && o.state == OpState::Running) {
            op.cancellable = cancellable;
        }
    }

    /// Resolves when the user cancels the operation.
    pub fn cancel_signal(&self, id: u64) -> Option<Arc<tokio::sync::Notify>> {
        self.lock().cancels.get(&id).cloned()
    }

    /// Cancels a queued operation, or asks a cancellable running one to
    /// stop. Returns whether the request was accepted.
    pub fn cancel(&self, id: u64) -> bool {
        let mut inner = self.lock();
        let Some(op) = inner.list.iter_mut().find(|o| o.id == id) else { return false };
        match op.state {
            OpState::Queued => {
                op.state = OpState::Cancelled;
                op.message = "Cancelled".into();
                op.cancellable = false;
                true
            }
            OpState::Running if op.cancellable => {
                op.message = "Cancelling…".into();
                op.cancellable = false;
                if let Some(signal) = inner.cancels.get(&id) {
                    signal.notify_one();
                }
                true
            }
            _ => false,
        }
    }

    /// Ends an operation: `Ok(note)` succeeded (the note may be empty),
    /// `Err` failed, and an error that [`is_cancelled`] marks it cancelled.
    pub fn finish(&self, id: u64, result: Result<String, &anyhow::Error>) {
        let mut inner = self.lock();
        let Some(op) = inner.list.iter_mut().find(|o| o.id == id) else { return };
        if !op.state.is_active() {
            return;
        }
        op.elapsed = op.started.map(|s| s.elapsed());
        op.fraction = None;
        op.cancellable = false;
        match result {
            Ok(note) => {
                op.state = OpState::Done;
                op.message = if note.is_empty() { "Done".into() } else { note };
            }
            Err(e) if is_cancelled(e) => {
                op.state = OpState::Cancelled;
                op.message = "Cancelled".into();
            }
            Err(e) => {
                op.state = OpState::Failed;
                op.message = format!("{e:#}");
                op.log.push(format!("Failed: {e:#}"));
            }
        }
        inner.cancels.remove(&id);
        trim_finished(&mut inner.list);
    }

    /// Replaces the message of a finished operation (an update that only
    /// takes effect after a restart).
    pub fn annotate(&self, id: u64, message: &str) {
        if let Some(op) = self.lock().list.iter_mut().find(|o| o.id == id) {
            op.message = message.to_string();
        }
    }

    /// Takes a failed or cancelled operation out of the list and returns
    /// what to run again.
    pub fn take_retry(&self, id: u64) -> Option<Retry> {
        let mut inner = self.lock();
        let pos =
            inner.list.iter().position(|o| o.id == id && matches!(o.state, OpState::Failed | OpState::Cancelled))?;
        Some(inner.list.remove(pos).retry)
    }

    pub fn clear_finished(&self) {
        self.lock().list.retain(|o| o.state.is_active());
    }

    pub fn snapshot(&self) -> Vec<Operation> {
        self.lock().list.clone()
    }
}

/// A progress line without its numbers.
fn shape(line: &str) -> String {
    line.chars().filter(|c| !c.is_ascii_digit()).collect()
}

fn trim_finished(list: &mut Vec<Operation>) {
    let finished = list.iter().filter(|o| !o.state.is_active()).count();
    let mut extra = finished.saturating_sub(KEEP_FINISHED);
    list.retain(|o| {
        if extra > 0 && !o.state.is_active() {
            extra -= 1;
            false
        } else {
            true
        }
    });
}

/// Waits for `work`, or stops it (dropping it kills the processes it
/// started) when the operation is cancelled.
pub async fn cancellable<T>(
    signal: Option<Arc<tokio::sync::Notify>>,
    work: impl std::future::Future<Output = anyhow::Result<T>>,
) -> anyhow::Result<T> {
    let Some(signal) = signal else { return work.await };
    tokio::select! {
        result = work => result,
        _ = signal.notified() => Err(Cancelled.into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn update(fp: &str) -> Retry {
        Retry::Update { fingerprint: fp.into() }
    }

    #[test]
    fn queue_is_idempotent_per_key() {
        let ops = Ops::default();
        let a = ops.queue("fp1", "One", OpKind::Update, update("fp1"));
        assert_eq!(ops.queue("fp1", "One", OpKind::Update, update("fp1")), a);
        let b = ops.queue("fp2", "Two", OpKind::Update, update("fp2"));
        assert_ne!(a, b);
        assert!(ops.start(a));
        ops.finish(a, Ok(String::new()));
        // Finished: asking again queues new work.
        assert_ne!(ops.queue("fp1", "One", OpKind::Update, update("fp1")), a);
    }

    #[test]
    fn cancel_queued_skips_the_work() {
        let ops = Ops::default();
        let id = ops.queue("fp", "App", OpKind::Update, update("fp"));
        assert!(ops.is_queued(id));
        assert!(ops.cancel(id));
        assert!(!ops.is_queued(id));
        assert!(!ops.start(id), "cancelled work must not start");
        assert_eq!(ops.snapshot()[0].state, OpState::Cancelled);
        assert_eq!(ops.take_retry(id), Some(update("fp")));
        assert!(ops.snapshot().is_empty());
    }

    #[test]
    fn running_work_cancels_only_when_allowed() {
        let ops = Ops::default();
        let id = ops.queue("fp", "App", OpKind::Update, update("fp"));
        assert!(ops.start(id));
        assert!(!ops.cancel(id), "an installer that runs cannot be stopped");
        ops.set_cancellable(id, true);
        assert!(ops.cancel(id));
        ops.finish(id, Err(&anyhow::Error::new(Cancelled)));
        assert_eq!(ops.snapshot()[0].state, OpState::Cancelled);
    }

    #[test]
    fn progress_and_failure_are_logged() {
        let ops = Ops::default();
        let id = ops.queue("fp", "App", OpKind::Install, update("fp"));
        ops.start(id);
        assert_eq!(ops.progress("fp", "Downloading…", Some(0.5)), Change::Step);
        assert_eq!(ops.progress("fp", "Downloading…", Some(0.5)), Change::None);
        assert_eq!(ops.progress("fp", "Downloading…", Some(0.7)), Change::Progress);
        assert_eq!(ops.progress("fp", "Downloading x-1.2.zip (0.3 of 13.6 MB)", Some(0.02)), Change::Step);
        assert_eq!(ops.progress("fp", "Downloading x-1.2.zip (13.6 of 13.6 MB)", Some(1.0)), Change::Progress);
        ops.finish(id, Err(&anyhow::anyhow!("hash mismatch")));
        let op = &ops.snapshot()[0];
        assert_eq!(op.state, OpState::Failed);
        assert_eq!(op.message, "hash mismatch");
        assert_eq!(
            op.log,
            ["Downloading…", "Downloading x-1.2.zip (13.6 of 13.6 MB)", "Failed: hash mismatch"],
            "lines that only differ in numbers collapse"
        );
        assert!(op.elapsed.is_some());
        assert_eq!(ops.progress("fp", "late line", None), Change::None, "finished work takes no progress");
    }

    #[test]
    fn retry_only_for_failed_or_cancelled() {
        let ops = Ops::default();
        let id = ops.queue("fp", "App", OpKind::Update, update("fp"));
        assert_eq!(ops.take_retry(id), None, "queued work is not retried");
        ops.start(id);
        ops.finish(id, Ok(String::new()));
        assert_eq!(ops.take_retry(id), None, "finished work is not retried");
    }

    #[test]
    fn old_finished_operations_are_dropped() {
        let ops = Ops::default();
        for i in 0..(KEEP_FINISHED + 5) {
            let key = format!("fp{i}");
            let id = ops.queue(&key, "App", OpKind::Update, update(&key));
            ops.start(id);
            ops.finish(id, Ok(String::new()));
        }
        let waiting = ops.queue("waiting", "App", OpKind::Update, update("waiting"));
        let list = ops.snapshot();
        assert_eq!(list.len(), KEEP_FINISHED + 1);
        assert_eq!(list[0].key, "fp5", "the oldest go first");
        assert!(list.iter().any(|o| o.id == waiting));
        ops.clear_finished();
        assert_eq!(ops.snapshot().len(), 1);
    }

    #[tokio::test]
    async fn cancellable_stops_work() {
        let ops = Ops::default();
        let id = ops.queue("fp", "App", OpKind::Install, update("fp"));
        ops.start(id);
        ops.set_cancellable(id, true);
        let signal = ops.cancel_signal(id);
        assert!(ops.cancel(id));
        let result: anyhow::Result<()> = cancellable(signal, std::future::pending()).await;
        assert!(is_cancelled(&result.unwrap_err()));
    }
}
