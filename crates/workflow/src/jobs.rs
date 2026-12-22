// SPDX-FileCopyrightText: 2026 dombyte
// SPDX-License-Identifier: Apache-2.0

//! Serial job schedule: one worker thread owns the [`Workspace`] and runs
//! one job at a time, user actions before maintenance. Callers get a receiver
//! for the result and never block on the database.
//!
//! Maintenance runs when the worker has been idle for [`MAINTENANCE_INTERVAL`]: a version if the
//! last one is older than a day and something changed. On shutdown the worker
//! writes a final version if something changed since the last one.
//!
//! shortcut: reads queue behind a running version write instead of using a second WAL reader
//! connection; add a read-only connection when the UI shows lag while large workspaces save a version.

use std::collections::VecDeque;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::PathBuf;
use std::sync::mpsc::{Receiver, channel};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread::JoinHandle;
use std::time::Duration;

use folio_storage::version::{self, Reason};

use folio_storage::Db;

use crate::copies::backup_after_version;
use crate::workspace::write_version;
use crate::{Error, Result, Workspace, save_version};

/// Idle time after which the worker checks for due maintenance.
pub const MAINTENANCE_INTERVAL: Duration = Duration::from_secs(15 * 60);
const VERSION_MAX_AGE: Duration = Duration::from_secs(24 * 60 * 60);

/// Job priority; lower variants run first.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Priority {
    User,
    Maintenance,
}

type Job = Box<dyn FnOnce(&mut Workspace) + Send>;

#[derive(Default)]
struct Queue {
    jobs: [VecDeque<Job>; 2],
    shutting_down: bool,
    maintenance_error: Option<Error>,
}

type Shared = Arc<(Mutex<Queue>, Condvar)>;

fn lock(shared: &Shared) -> MutexGuard<'_, Queue> {
    // Jobs run outside the lock, so a poisoned mutex still holds a consistent queue.
    shared.0.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Writes whatever maintenance is due. Does nothing while the workspace is closed.
pub fn run_due_maintenance(workspace: &mut Workspace) -> Result<Option<PathBuf>> {
    if workspace.is_closed() {
        return Ok(None);
    }
    let due = version::versions(&workspace.layout)?.first().and_then(|v| v.created.elapsed().ok()).is_none_or(|age| age >= VERSION_MAX_AGE);
    if due && let Some(path) = write_version(workspace, Reason::Auto)? {
        backup_after_version(workspace, Reason::Auto)?;
        return Ok(Some(path));
    }
    // A drive that is away is reported when a version is written and on opening, not on every idle tick.
    match crate::catch_up_backup(workspace) {
        Err(Error::MirrorUnavailable(_)) => Ok(None),
        done => done.map(|()| None),
    }
}

/// The full check after opening: every page read against its checksum and every
/// index against its table. It runs on a
/// read-only connection of its own and a thread of its own, so it never holds the worker: at 1M
/// entries it takes over ten seconds. Dropping the handle (on close) interrupts it and waits.
pub struct FullCheckRun {
    interrupt: folio_storage::InterruptHandle,
    thread: Option<JoinHandle<()>>,
}

impl std::fmt::Debug for FullCheckRun {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FullCheckRun").finish_non_exhaustive()
    }
}

impl FullCheckRun {
    /// Opens the check's connection and starts it; `done` runs on the check's
    /// thread, also when the check was interrupted (with an error then).
    pub fn start(workspace: &Workspace, done: impl FnOnce(Result<Option<String>>) + Send + 'static) -> Result<Self> {
        if workspace.is_closed() {
            return Err(Error::Closed);
        }
        let checker = Db::checker(&workspace.layout)?;
        let interrupt = checker.interrupt_handle();
        let thread = std::thread::Builder::new().name("folio-check".into()).spawn(move || done(checker.run().map_err(Error::from)))?;
        Ok(Self { interrupt, thread: Some(thread) })
    }
}

impl Drop for FullCheckRun {
    fn drop(&mut self) {
        self.interrupt.interrupt();
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// Handle to the worker thread that owns the workspace.
pub struct JobRunner {
    shared: Shared,
    worker: Option<JoinHandle<Workspace>>,
}

impl std::fmt::Debug for JobRunner {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("JobRunner").finish_non_exhaustive()
    }
}

impl JobRunner {
    /// Moves `workspace` onto a new worker thread.
    pub fn start(workspace: Workspace) -> std::io::Result<Self> {
        Self::start_with_interval(workspace, MAINTENANCE_INTERVAL)
    }

    fn start_with_interval(mut workspace: Workspace, interval: Duration) -> std::io::Result<Self> {
        let shared: Shared = Arc::default();
        let worker_shared = Arc::clone(&shared);
        let worker = std::thread::Builder::new().name("folio-jobs".into()).spawn(move || {
            while let Some(job) = next_job(&worker_shared, interval) {
                // A panicking job must not take the workspace down; its caller sees a closed channel.
                let _ = catch_unwind(AssertUnwindSafe(|| job(&mut workspace)));
            }
            if let Err(e) = save_version(&mut workspace, Reason::Auto)
                && !matches!(e, Error::Closed)
            {
                lock(&worker_shared).maintenance_error = Some(e);
            }
            workspace
        })?;
        Ok(Self { shared, worker: Some(worker) })
    }

    /// Queues `job`; the receiver yields its result once it ran.
    pub fn submit<R: Send + 'static>(&self, priority: Priority, job: impl FnOnce(&mut Workspace) -> R + Send + 'static) -> Receiver<R> {
        let (tx, rx) = channel();
        let job: Job = Box::new(move |workspace| {
            let _ = tx.send(job(workspace));
        });
        lock(&self.shared).jobs[priority as usize].push_back(job);
        self.shared.1.notify_one();
        rx
    }

    /// Queues `job`; `done` runs on the worker with its result, with [`Error::Panicked`] if it panicked.
    pub fn submit_with<R: 'static>(
        &self,
        priority: Priority,
        job: impl FnOnce(&mut Workspace) -> Result<R> + Send + 'static,
        done: impl FnOnce(Result<R>) + Send + 'static,
    ) {
        let job: Job = Box::new(move |workspace| done(catch_unwind(AssertUnwindSafe(|| job(workspace))).unwrap_or(Err(Error::Panicked))));
        lock(&self.shared).jobs[priority as usize].push_back(job);
        self.shared.1.notify_one();
    }

    /// The last failure of an automatic version or backup, if any; reading clears it.
    pub fn take_maintenance_error(&self) -> Option<Error> {
        lock(&self.shared).maintenance_error.take()
    }

    /// Runs the queued jobs, writes the version on exit and returns the workspace.
    pub fn shutdown(mut self) -> Option<Workspace> {
        self.stop()
    }

    fn stop(&mut self) -> Option<Workspace> {
        lock(&self.shared).shutting_down = true;
        self.shared.1.notify_one();
        self.worker.take()?.join().ok()
    }
}

impl Drop for JobRunner {
    fn drop(&mut self) {
        self.stop();
    }
}

fn next_job(shared: &Shared, interval: Duration) -> Option<Job> {
    let mut queue = lock(shared);
    loop {
        if let Some(job) = queue.jobs.iter_mut().find_map(VecDeque::pop_front) {
            return Some(job);
        }
        if queue.shutting_down {
            return None;
        }
        let (guard, wait) = shared.1.wait_timeout(queue, interval).unwrap_or_else(PoisonError::into_inner);
        queue = guard;
        if wait.timed_out() && queue.jobs.iter().all(VecDeque::is_empty) && !queue.shutting_down {
            let maintenance_shared = Arc::clone(shared);
            return Some(Box::new(move |workspace| {
                if let Err(e) = run_due_maintenance(workspace) {
                    lock(&maintenance_shared).maintenance_error = Some(e);
                }
            }));
        }
    }
}

#[cfg(test)]
mod tests {
    use std::assert_matches;
    use std::sync::mpsc::RecvTimeoutError;

    use super::*;
    use crate::create_workspace;

    const WAIT: Duration = Duration::from_secs(10);

    #[test]
    fn an_idle_tick_does_not_repeat_that_the_drive_is_away() {
        let dir = tempfile::tempdir().unwrap();
        let mut workspace = create_workspace(&dir.path().join("w")).unwrap();
        let usb = dir.path().join("usb");
        std::fs::create_dir(&usb).unwrap();
        crate::set_backup_mirror(&mut workspace, Some(&usb)).unwrap();
        std::fs::remove_dir_all(&usb).unwrap();
        assert_matches!(run_due_maintenance(&mut workspace), Err(Error::MirrorUnavailable(_)), "told once, with the version");
        assert_eq!(run_due_maintenance(&mut workspace).unwrap(), None);
    }

    fn versions(dir: &std::path::Path) -> usize {
        version::versions(&folio_storage::Layout::new(dir)).unwrap().len()
    }

    #[test]
    fn user_jobs_run_before_maintenance_and_panics_are_contained() {
        let dir = tempfile::tempdir().unwrap();
        let runner = JobRunner::start(create_workspace(dir.path()).unwrap()).unwrap();
        let (release, gate) = channel::<()>();
        let blocker = runner.submit(Priority::User, move |_| gate.recv().unwrap());
        let order = Arc::new(Mutex::new(Vec::new()));
        let mut receivers = Vec::new();
        for (p, tag) in [(Priority::Maintenance, "m"), (Priority::User, "u")] {
            let order = Arc::clone(&order);
            receivers.push(runner.submit(p, move |_| order.lock().unwrap().push(tag)));
        }
        let panicked = runner.submit(Priority::User, |_| -> () { panic!("job failure") });
        release.send(()).unwrap();
        blocker.recv_timeout(WAIT).unwrap();
        for r in receivers {
            r.recv_timeout(WAIT).unwrap();
        }
        assert_eq!(*order.lock().unwrap(), ["u", "m"]);
        assert_matches!(panicked.recv_timeout(WAIT), Err(RecvTimeoutError::Disconnected));
        assert!(!runner.submit(Priority::User, |v| v.is_closed()).recv_timeout(WAIT).unwrap(), "worker survives a panic");
    }

    #[test]
    fn callbacks_always_fire() {
        let dir = tempfile::tempdir().unwrap();
        let runner = JobRunner::start(create_workspace(dir.path()).unwrap()).unwrap();
        let (tx, rx) = channel();
        let tx2 = tx.clone();
        runner.submit_with(Priority::User, |_| -> Result<u8> { panic!("job failure") }, move |r| tx.send(r).unwrap());
        runner.submit_with(Priority::User, |_| Ok(7), move |r| tx2.send(r).unwrap());
        assert_matches!(rx.recv_timeout(WAIT).unwrap(), Err(Error::Panicked));
        assert_matches!(rx.recv_timeout(WAIT).unwrap(), Ok(7));
    }

    #[test]
    fn idle_maintenance_and_version_on_exit() {
        let dir = tempfile::tempdir().unwrap();
        let mut workspace = create_workspace(dir.path()).unwrap();
        crate::create_account(&mut workspace, "Giro", folio_core::AccountKind::Checking, folio_core::Currency::EUR, 0, None).unwrap();
        let runner = JobRunner::start_with_interval(workspace, Duration::from_millis(50)).unwrap();
        let deadline = std::time::Instant::now() + WAIT;
        while versions(dir.path()) == 0 && std::time::Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(versions(dir.path()), 1, "idle maintenance writes the daily version, once");
        assert!(runner.take_maintenance_error().is_none());
        let mut workspace = runner.shutdown().unwrap();
        assert_eq!(versions(dir.path()), 1, "nothing changed since, so no version on exit");
        assert_eq!(run_due_maintenance(&mut workspace).unwrap(), None, "nothing due right after");

        crate::create_account(&mut workspace, "Spar", folio_core::AccountKind::Savings, folio_core::Currency::EUR, 0, None).unwrap();
        drop(JobRunner::start(workspace).unwrap().shutdown());
        assert_eq!(versions(dir.path()), 2, "a change gets its version on exit");
    }
}
