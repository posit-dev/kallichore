//
// policy.rs
//
// Copyright (C) 2026 Posit Software, PBC. All rights reserved.
// Licensed under the Elastic License 2.0. See LICENSE.txt for license information.
//
//

//! Suspending several sessions at once (plan decision D11), and what the
//! server does with its sessions when it shuts down.

use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;

use kallichore_api::models::{
    self, SessionSuspendResultStatus as Outcome, ShutdownAction, SuspendReason,
    UnserializableAction,
};

use super::store;
use crate::kernel_session::KernelSession;
use crate::kernel_state::KernelState;

const POLL: Duration = Duration::from_millis(100);

type Sessions = Arc<RwLock<Vec<KernelSession>>>;

/// Server-wide suspend settings, set from the command line and
/// `POST /server_configuration`.
#[derive(Clone, Copy)]
pub struct Settings {
    pub shutdown_action: ShutdownAction,
    pub unserializable: UnserializableAction,
    pub expire_days: u32,
    pub no_client_grace: Duration,
}

static SETTINGS: RwLock<Settings> = RwLock::new(Settings {
    shutdown_action: ShutdownAction::Exit,
    unserializable: UnserializableAction::Skip,
    expire_days: 0,
    no_client_grace: Duration::from_secs(30),
});

pub fn settings() -> Settings {
    *SETTINGS.read().unwrap()
}

pub fn update_settings(f: impl FnOnce(&mut Settings)) {
    f(&mut SETTINGS.write().unwrap())
}

/// The reason to suspend sessions with when the server shuts down, or
/// `None` if its shutdown action is to stop them.
pub fn shutdown_suspend(reason: SuspendReason) -> Option<SuspendReason> {
    (settings().shutdown_action == ShutdownAction::Suspend && store().is_some()).then_some(reason)
}

static BEFORE_EXIT: Mutex<Option<Box<dyn FnOnce() + Send>>> = Mutex::new(None);

/// Run `f` just before the server exits.
pub fn before_exit(f: Box<dyn FnOnce() + Send>) {
    *BEFORE_EXIT.lock().unwrap() = Some(f);
}

/// A suspend-all or shutdown in progress. One runs at a time.
struct Operation {
    sessions: Sessions,
    /// A client attaching cancels it (D13).
    cancellable: AtomicBool,
    cancelled: AtomicBool,
    /// Exit the server when it ends, unless cancelled.
    exit: AtomicBool,
    /// Wait for busy sessions to finish running code, then suspend them, for
    /// as long as clients can cancel the operation.
    wait_for_busy: AtomicBool,
}

impl Operation {
    fn waits_for_busy(&self) -> bool {
        self.wait_for_busy.load(SeqCst) && self.cancellable.load(SeqCst)
    }

    /// Stop clients from cancelling the operation. Returns `false` if one
    /// already has.
    fn commit(&self) -> bool {
        // `on_attach` cancels under this lock
        let _current = OPERATION.lock().unwrap();
        self.cancellable.store(false, SeqCst);
        !self.cancelled.load(SeqCst)
    }
}

static OPERATION: Mutex<Option<Arc<Operation>>> = Mutex::new(None);

/// The running operation; ending it without exiting clears it.
struct Running(Arc<Operation>);

impl Drop for Running {
    fn drop(&mut self) {
        let mut op = OPERATION.lock().unwrap();
        if op.as_ref().is_some_and(|o| Arc::ptr_eq(o, &self.0)) {
            *op = None;
        }
    }
}

/// Start an operation, or return the one already running.
fn begin(sessions: Sessions, cancellable: bool) -> Result<Running, Arc<Operation>> {
    let mut current = OPERATION.lock().unwrap();
    if let Some(op) = current.as_ref() {
        return Err(op.clone());
    }
    let op = Arc::new(Operation {
        sessions,
        cancellable: AtomicBool::new(cancellable),
        cancelled: AtomicBool::new(false),
        exit: AtomicBool::new(false),
        wait_for_busy: AtomicBool::new(false),
    });
    *current = Some(op.clone());
    Ok(Running(op))
}

/// Shut the server down: with `suspend`, suspend every running session that
/// can be (best effort), waiting for busy ones unless the shutdown cannot be
/// cancelled; then stop the remaining kernels and exit. If an
/// operation is already running, the server exits when it ends instead; a
/// shutdown that cannot be cancelled runs itself if a client cancelled that
/// operation.
pub async fn shutdown_and_exit(
    sessions: Sessions,
    suspend: Option<SuspendReason>,
    cancellable: bool,
) {
    let mut joined = false;
    let run = loop {
        match begin(sessions.clone(), cancellable) {
            Ok(run) => break run,
            Err(op) => {
                if !joined {
                    log::info!("Shutdown requested during a suspend-all; exiting when it ends");
                    joined = true;
                }
                op.exit.store(true, SeqCst);
                if cancellable {
                    return;
                }
                op.cancellable.store(false, SeqCst);
                tokio::time::sleep(POLL).await;
            }
        }
    };
    run.0.exit.store(true, SeqCst);
    if let Some(reason) = suspend {
        log::info!("Suspending sessions before exiting ({})", reason);
        run.0.wait_for_busy.store(true, SeqCst);
        suspend_before_exit(
            &run.0,
            &models::SuspendAll::new(models::SuspendAllMode::BestEffort, reason),
        )
        .await;
    }
    finish(run).await;
}

/// `POST /suspend`. With `shutdown`, the server exits afterwards: in best
/// effort mode always, in strict mode only if every session was suspended.
pub async fn suspend_all_request(
    sessions: Sessions,
    req: &models::SuspendAll,
) -> Result<(bool, models::SuspendAllResult), super::SuspendError> {
    let run = begin(sessions, req.reason != SuspendReason::User).map_err(|_| {
        super::SuspendError::InvalidState("A suspend-all or shutdown is already in progress".into())
    })?;
    let best_effort = req.mode == models::SuspendAllMode::BestEffort;
    let (mut ok, mut result) = if best_effort && req.shutdown == Some(true) {
        (true, suspend_before_exit(&run.0, req).await)
    } else {
        suspend_all(&run.0, req, false).await
    };
    if run.0.exit.load(SeqCst) && !run.0.cancelled.load(SeqCst) {
        // A shutdown joined: the server is exiting, so save what can be saved
        // before the rest is stopped
        log::info!("Shutdown during a suspend-all; suspending the rest best effort");
        let mut rest = req.clone();
        rest.mode = models::SuspendAllMode::BestEffort;
        if best_effort {
            // Retrying a failed suspend could delay the exit by its timeouts;
            // a blocked one was never started
            rest.session_ids = Some(blocked(&result));
        }
        let second = suspend_before_exit(&run.0, &rest).await;
        merge(&mut result, second);
        ok = true;
    }
    if req.shutdown == Some(true)
        && (best_effort
            || result
                .results
                .iter()
                .all(|r| r.status == Outcome::Suspended))
    {
        run.0.exit.store(true, SeqCst);
    }
    let exiting = run.0.exit.load(SeqCst) && !run.0.cancelled.load(SeqCst);
    result.exiting = Some(exiting);
    if exiting {
        // The exit stops every session that is still running
        for r in result.results.iter_mut() {
            if matches!(r.status, Outcome::Blocked | Outcome::Failed) {
                r.status = Outcome::ShutDown;
            }
        }
        tokio::spawn(finish(run));
    }
    Ok((ok, result))
}

/// A client attached to a session. If the session is being suspended
/// automatically, cancel that suspend and the operation it belongs to. An
/// operation that waits for busy sessions is cancelled by a client attaching
/// to any running session.
pub async fn on_attach(state: &tokio::sync::RwLock<KernelState>) {
    let state = state.read().await;
    let automatic = state.status == models::Status::Suspending
        && state
            .suspend_info
            .as_ref()
            .is_some_and(|info| info.reason != SuspendReason::User);
    let cancel = state.suspend_cancel.as_ref().filter(|_| automatic);
    if let Some(op) = OPERATION.lock().unwrap().as_ref() {
        if cancel.is_none() && !(op.waits_for_busy() && is_running(state.status)) {
            return;
        }
        if !op.cancellable.load(SeqCst) {
            log::info!(
                "[session {}] Client attached during a shutdown that cannot be cancelled",
                state.session_id
            );
            return;
        }
        log::info!(
            "[session {}] Client attached; cancelling the shutdown or suspend-all",
            state.session_id
        );
        op.cancelled.store(true, SeqCst);
    }
    if let Some(cancel) = cancel {
        log::info!(
            "[session {}] Client attached; cancelling the automatic suspend",
            state.session_id
        );
        cancel.notify_one();
    }
}

/// End an operation: exit if asked to, unless a client cancelled it.
async fn finish(run: Running) {
    let op = &run.0;
    if op.cancelled.load(SeqCst) {
        log::info!("Suspend cancelled by a client; the server keeps running");
        return;
    }
    if !op.exit.load(SeqCst) {
        return;
    }
    op.cancellable.store(false, SeqCst);
    let sessions = op.sessions.read().unwrap().clone();
    let mut running = vec![];
    for session in sessions {
        if is_running(session.state.read().await.status) {
            running.push(session);
        }
    }
    if running.is_empty() {
        // Let the response to the request that started this go out
        tokio::time::sleep(Duration::from_secs(1)).await;
    } else {
        log::info!("Shutting down {} running sessions", running.len());
        // A session resumed from a snapshot has moved on from it, so the
        // snapshot must not be resumed again
        for session in &running {
            if session.state.read().await.restore.is_some() {
                session.restore_finished().await;
            }
        }
        futures::future::join_all(running.iter().map(|s| s.stop_kernel())).await;
    }
    if let Some(f) = BEFORE_EXIT.lock().unwrap().take() {
        f();
    }
    log::info!("All sessions have exited; exiting Kallichore server.");
    std::process::exit(0);
}

fn is_running(status: models::Status) -> bool {
    !matches!(
        status,
        models::Status::Exited | models::Status::Uninitialized | models::Status::Suspended
    )
}

fn result(session: &KernelSession, status: Outcome) -> models::SessionSuspendResult {
    models::SessionSuspendResult::new(session.connection.session_id.clone(), status)
}

fn blocked(result: &models::SuspendAllResult) -> Vec<String> {
    let blocked = result
        .results
        .iter()
        .filter(|r| r.status == Outcome::Blocked);
    blocked.map(|r| r.session_id.clone()).collect()
}

/// Update `result` with the outcomes of a later pass.
fn merge(result: &mut models::SuspendAllResult, later: models::SuspendAllResult) {
    for r in later.results {
        match result
            .results
            .iter_mut()
            .find(|f| f.session_id == r.session_id)
        {
            Some(first) if first.status == Outcome::Suspended => {}
            Some(first) => *first = r,
            None => result.results.push(r),
        }
    }
    result.cancelled = later.cancelled;
}

/// Suspend what can be saved (best effort) before the server exits.
///
/// The exit stops child processes whether or not their session is saved, so
/// they don't block. Their sessions wait until a client can no longer cancel
/// the exit.
async fn suspend_before_exit(op: &Operation, req: &models::SuspendAll) -> models::SuspendAllResult {
    let (_, mut result) = suspend_all(op, req, !op.cancellable.load(SeqCst)).await;
    let blocked = blocked(&result);
    if !blocked.is_empty() && op.commit() {
        let mut rest = req.clone();
        rest.session_ids = Some(blocked);
        let (_, second) = suspend_all(op, &rest, true).await;
        merge(&mut result, second);
    }
    result
}

/// Suspend the operation's sessions. Strict mode refuses (returning `false`)
/// if any session has blockers; best effort suspends what it can.
async fn suspend_all(
    op: &Operation,
    req: &models::SuspendAll,
    allow_child_processes: bool,
) -> (bool, models::SuspendAllResult) {
    let sessions = op.sessions.read().unwrap().clone();
    let mut targets = vec![];
    for session in sessions {
        let status = session.state.read().await.status;
        let wanted = match &req.session_ids {
            Some(ids) => ids.contains(&session.connection.session_id),
            None => is_running(status),
        };
        if wanted {
            targets.push(session);
        }
    }
    let mut suspend = models::SuspendSession::new(req.reason);
    suspend.unserializable = Some(settings().unserializable);
    suspend.allow_child_processes = Some(allow_child_processes);

    if req.mode == models::SuspendAllMode::Strict {
        let mut refused = vec![];
        for session in &targets {
            match session.suspend_check(&suspend).await {
                Ok(check) if check.blockers.is_empty() => {}
                Ok(check) => {
                    let mut r = result(session, Outcome::Blocked);
                    r.blockers = Some(check.blockers);
                    refused.push(r);
                }
                Err(e) => {
                    let mut r = result(session, Outcome::Failed);
                    r.error = Some(e.to_string());
                    refused.push(r);
                }
            }
        }
        if !refused.is_empty() {
            return (false, models::SuspendAllResult::new(refused));
        }
    }

    let results = futures::future::join_all(
        targets
            .iter()
            .map(|session| suspend_and_wait(op, session, &suspend)),
    )
    .await;
    for r in results.iter().filter(|r| r.status != Outcome::Suspended) {
        log::warn!(
            "[session {}] Not suspended ({:?}): {:?} {:?}",
            r.session_id,
            r.status,
            r.error,
            r.blockers
        );
    }
    let mut result = models::SuspendAllResult::new(results);
    result.cancelled = Some(op.cancelled.load(SeqCst));
    (true, result)
}

/// Suspend one session and wait for the outcome. A session already being
/// suspended (by someone else) is waited for.
async fn suspend_and_wait(
    op: &Operation,
    session: &KernelSession,
    req: &models::SuspendSession,
) -> models::SessionSuspendResult {
    let ours = session.state.read().await.status != models::Status::Suspending;
    let mut waiting = false;
    while ours {
        if op.cancelled.load(SeqCst) {
            return result(session, Outcome::Cancelled);
        }
        match session.suspend(req).await {
            Ok(check) if check.blockers.is_empty() => break,
            // An exited kernel counts as busy too, but never becomes idle
            Ok(check)
                if op.waits_for_busy()
                    && check.blockers.iter().any(|b| b.kind == "busy")
                    && is_running(session.state.read().await.status) =>
            {
                if !waiting {
                    log::info!(
                        "[session {}] Busy; suspending it when it is idle",
                        session.connection.session_id
                    );
                    waiting = true;
                }
                tokio::time::sleep(POLL).await;
            }
            Ok(check) => {
                let mut r = result(session, Outcome::Blocked);
                r.blockers = Some(check.blockers);
                return r;
            }
            Err(e) => {
                let mut r = result(session, Outcome::Failed);
                r.error = Some(e.to_string());
                return r;
            }
        }
    }
    let mut cancel_sent = false;
    loop {
        if ours && !cancel_sent && op.cancelled.load(SeqCst) {
            let _ = session.cancel_suspend().await;
            cancel_sent = true;
        }
        // The suspend is over once its cancel handle is gone
        let state = session.state.read().await;
        match state.status {
            _ if state.suspend_cancel.is_some() => {}
            models::Status::Suspended => return result(session, Outcome::Suspended),
            _ if op.cancelled.load(SeqCst) => return result(session, Outcome::Cancelled),
            _ => {
                let mut r = result(session, Outcome::Failed);
                if let Some(f) = &state.suspend_failure {
                    r.error = Some(f.error.clone());
                    r.blockers = Some(f.blockers.clone());
                }
                return r;
            }
        }
        drop(state);
        tokio::time::sleep(POLL).await;
    }
}
