//
// policy.rs
//
// Copyright (C) 2026 Posit Software, PBC. All rights reserved.
// Licensed under the Elastic License 2.0. See LICENSE.txt for license information.
//
//

//! Suspending several sessions at once (plan decision D11), and what the
//! server does with its sessions when it shuts down.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

use kallichore_api::models::{
    self, BlockedAction, SessionSuspendResultStatus as Outcome, ShutdownAction, SuspendReason,
    UnserializableAction,
};

use super::store;
use crate::kernel_session::KernelSession;
use crate::kernel_state::KernelState;

const POLL: Duration = Duration::from_millis(100);
const IDLE_POLL: Duration = Duration::from_secs(1);
/// The longest wait before trying again to suspend an idle session.
const IDLE_RETRY: Duration = Duration::from_secs(600);

type Sessions = Arc<RwLock<Vec<KernelSession>>>;

/// Server-wide suspend settings, set from the command line and
/// `POST /server_configuration`.
#[derive(Clone, Copy)]
pub struct Settings {
    pub shutdown_action: ShutdownAction,
    pub unserializable: UnserializableAction,
    pub expire_days: u32,
    pub no_client_grace: Duration,
    /// How long a session is idle and disconnected before it is suspended;
    /// zero means never.
    pub idle_suspend: Duration,
    /// What to do with a session that can't be suspended then.
    pub idle_suspend_blocked: BlockedAction,
}

static SETTINGS: RwLock<Settings> = RwLock::new(Settings {
    shutdown_action: ShutdownAction::Exit,
    unserializable: UnserializableAction::Skip,
    expire_days: 0,
    no_client_grace: Duration::from_secs(30),
    idle_suspend: Duration::ZERO,
    idle_suspend_blocked: BlockedAction::Keep,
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
    /// Too late to become cancellable: the exit may have stopped something.
    committed: AtomicBool,
    /// Exit the server when it ends. Cancelling clears it, so in a cancelled
    /// operation it means that a shutdown was requested since.
    exit: AtomicBool,
    /// Wait for busy sessions to finish running code, then suspend them, for
    /// as long as clients can cancel the operation.
    wait_for_busy: AtomicBool,
}

impl Operation {
    fn new(sessions: Sessions, cancellable: bool, exit: bool) -> Self {
        Operation {
            sessions,
            cancellable: AtomicBool::new(cancellable),
            cancelled: AtomicBool::new(false),
            committed: AtomicBool::new(false),
            exit: AtomicBool::new(exit),
            wait_for_busy: AtomicBool::new(false),
        }
    }

    fn waits_for_busy(&self) -> bool {
        self.wait_for_busy.load(SeqCst) && self.cancellable.load(SeqCst)
    }

    /// Commit to the exit, which clients can then no longer cancel. Returns
    /// `false` if one already has.
    fn commit(&self) -> bool {
        // Clients cancel, and shutdowns join, under this lock
        let _current = OPERATION.lock().unwrap();
        if self.cancelled.load(SeqCst) {
            return false;
        }
        self.cancellable.store(false, SeqCst);
        self.committed.store(true, SeqCst);
        true
    }

    /// Have the operation end in an exit. Call with `OPERATION` locked.
    fn join(&self, suspend: bool, cancellable: bool) {
        self.wait_for_busy.store(suspend, SeqCst);
        let exiting = self.exit.swap(true, SeqCst);
        if !cancellable {
            self.cancellable.store(false, SeqCst);
        } else if !exiting && !self.committed.load(SeqCst) {
            self.cancellable.store(true, SeqCst);
        }
    }

    fn is_running(&self) -> bool {
        let current = OPERATION.lock().unwrap();
        current.as_ref().is_some_and(|op| std::ptr::eq(&**op, self))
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

/// Start an operation, or call `join` on the one already running and return it.
fn begin(
    sessions: Sessions,
    cancellable: bool,
    exit: bool,
    join: impl FnOnce(&Operation),
) -> Result<Running, Arc<Operation>> {
    let mut current = OPERATION.lock().unwrap();
    if let Some(op) = current.as_ref() {
        join(op);
        return Err(op.clone());
    }
    let op = Arc::new(Operation::new(sessions, cancellable, exit));
    *current = Some(op.clone());
    Ok(Running(op))
}

/// Shut the server down: with `suspend`, suspend every running session that
/// can be (best effort), waiting for busy ones unless the shutdown cannot be
/// cancelled; then stop the remaining kernels and exit. If an
/// operation is already running, the server exits when it ends instead, and
/// `suspend` decides whether it waits for busy sessions. If that operation ends
/// without exiting, the shutdown runs itself, unless a client cancelled it too.
pub async fn shutdown_and_exit(
    sessions: Sessions,
    suspend: Option<SuspendReason>,
    cancellable: bool,
) {
    let run = loop {
        let join = |op: &Operation| op.join(suspend.is_some(), cancellable);
        match begin(sessions.clone(), cancellable, true, join) {
            Ok(run) => break run,
            Err(op) => {
                log::info!("Shutdown requested during a suspend-all; exiting when it ends");
                while op.is_running() {
                    tokio::time::sleep(POLL).await;
                }
                if !op.exit.load(SeqCst) {
                    return;
                }
            }
        }
    };
    if let Some(reason) = suspend {
        log::info!("Suspending sessions before exiting ({})", reason);
        run.0.wait_for_busy.store(true, SeqCst);
        suspend_before_exit(
            &run.0,
            &models::SuspendAll::new(models::SuspendAllMode::BestEffort, reason),
            models::SuspendAllResult::new(vec![]),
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
    let run = begin(sessions, req.reason != SuspendReason::User, false, |_| {}).map_err(|_| {
        super::SuspendError::InvalidState("A suspend-all or shutdown is already in progress".into())
    })?;
    let best_effort = req.mode == models::SuspendAllMode::BestEffort;
    let (mut ok, mut result) = if best_effort && req.shutdown == Some(true) {
        let none = models::SuspendAllResult::new(vec![]);
        (true, suspend_before_exit(&run.0, req, none).await)
    } else {
        let targets = targets(&run.0, req).await;
        suspend_all(&run.0, req, targets, false).await
    };
    if run.0.exit.load(SeqCst) && !run.0.cancelled.load(SeqCst) {
        // A shutdown joined: the server is exiting, so save what can be saved
        // before the rest is stopped
        log::info!("Shutdown during a suspend-all; suspending the rest best effort");
        let mut rest = req.clone();
        rest.mode = models::SuspendAllMode::BestEffort;
        if rest.reason == SuspendReason::User {
            rest.reason = SuspendReason::Shutdown;
        }
        if run.0.wait_for_busy.load(SeqCst) {
            rest.session_ids = None;
        }
        // Only a strict suspend-all has its failures retried
        let earlier = if best_effort {
            result.clone()
        } else {
            models::SuspendAllResult::new(vec![])
        };
        let later = suspend_before_exit(&run.0, &rest, earlier).await;
        merge(&mut result, later);
        ok = true;
    }
    let exit = req.shutdown == Some(true)
        && (best_effort
            || result
                .results
                .iter()
                .all(|r| r.status == Outcome::Suspended));
    let exiting = (exit || run.0.exit.load(SeqCst)) && run.0.commit();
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
/// operation that waits for busy sessions is cancelled by a client attaching to
/// any session whose kernel is running or yet to start.
pub async fn on_attach(state: &tokio::sync::RwLock<KernelState>) {
    let state = state.read().await;
    let in_use = is_running(state.status) || state.status == models::Status::Uninitialized;
    cancel_for_client(&state, in_use);
}

/// A client asked to start, adopt, resume or restart a session, which cancels
/// an operation that waits for busy sessions.
pub async fn on_start(state: &tokio::sync::RwLock<KernelState>) {
    cancel_for_client(&*state.read().await, true);
}

fn cancel_for_client(state: &KernelState, in_use: bool) {
    let automatic = state.status == models::Status::Suspending
        && state
            .suspend_info
            .as_ref()
            .is_some_and(|info| info.reason != SuspendReason::User);
    let cancel = state.suspend_cancel.as_ref().filter(|_| automatic);
    if let Some(op) = OPERATION.lock().unwrap().as_ref() {
        if cancel.is_none() && !(op.waits_for_busy() && in_use) {
            return;
        }
        if !op.cancellable.load(SeqCst) {
            log::info!(
                "[session {}] Client using the session during a shutdown that cannot be cancelled",
                state.session_id
            );
            return;
        }
        log::info!(
            "[session {}] Client using the session; cancelling the shutdown or suspend-all",
            state.session_id
        );
        op.cancelled.store(true, SeqCst);
        op.exit.store(false, SeqCst);
    }
    if let Some(cancel) = cancel {
        log::info!(
            "[session {}] Client attached; cancelling the automatic suspend",
            state.session_id
        );
        cancel.notify_one();
    }
}

/// End an operation by exiting, unless a client cancelled it.
async fn finish(run: Running) {
    let op = &run.0;
    if !op.commit() {
        log::info!("Suspend cancelled by a client; the server keeps running");
        return;
    }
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
        futures::future::join_all(running.iter().map(stop)).await;
    }
    if let Some(f) = BEFORE_EXIT.lock().unwrap().take() {
        f();
    }
    log::info!("All sessions have exited; exiting Kallichore server.");
    std::process::exit(0);
}

/// Stop a session without saving it.
async fn stop(session: &KernelSession) {
    // A session resumed from a snapshot has moved on from it, so the snapshot
    // must not be resumed again
    if session.state.read().await.restore.is_some() {
        session.restore_finished().await;
    }
    session.stop_kernel().await;
}

/// Suspend each session that has been idle and disconnected for the
/// `idle_suspend` setting, for as long as the server runs.
pub async fn idle_suspend_task(sessions: Sessions) {
    // When to try each session that is due again
    let mut next_try: HashMap<String, Instant> = HashMap::new();
    loop {
        tokio::time::sleep(IDLE_POLL).await;
        let after = settings().idle_suspend;
        if after.is_zero() || store().is_none() || OPERATION.lock().unwrap().is_some() {
            continue;
        }
        let all = sessions.read().unwrap().clone();
        let mut due = HashSet::new();
        for session in all {
            let idle = session.state.read().await.idle_since;
            if !idle.is_some_and(|i| i.elapsed() >= after)
                || !is_detached_for(&session, after).await
            {
                continue;
            }
            let id = session.connection.session_id.clone();
            due.insert(id.clone());
            let now = Instant::now();
            if next_try.get(&id).is_some_and(|at| *at > now) {
                continue;
            }
            next_try.insert(id, now + after.min(IDLE_RETRY));
            tokio::spawn(suspend_idle(session, sessions.clone(), after));
        }
        next_try.retain(|id, _| due.contains(id));
    }
}

/// Whether the session is idle and has been disconnected for `after`.
async fn is_detached_for(session: &KernelSession, after: Duration) -> bool {
    let state = session.state.read().await;
    let restoring = state
        .restore
        .as_ref()
        .is_some_and(|r| r.state == models::RestoreProgressState::Preparing);
    state.status == models::Status::Idle
        && !restoring
        && !state.connected
        && state.connection_changed.elapsed() >= after
}

/// Suspend an idle session. If it can't be suspended, leave it running or stop
/// it, as the `idle_suspend_blocked` setting says.
async fn suspend_idle(session: KernelSession, sessions: Sessions, after: Duration) {
    let id = session.connection.session_id.clone();
    let stop_blocked = settings().idle_suspend_blocked == BlockedAction::Stop;
    log::info!(
        "[session {}] Idle and disconnected for {:?}; suspending",
        id,
        after
    );
    let mut req = models::SuspendSession::new(SuspendReason::Idle);
    if stop_blocked {
        req.unserializable = Some(UnserializableAction::Skip);
        req.allow_child_processes = Some(true);
    }
    let outcome = suspend_and_wait(&Operation::new(sessions, true, false), &session, &req).await;
    if outcome.status == Outcome::Suspended {
        return;
    }
    log::warn!(
        "[session {}] Idle session not suspended ({:?}): {:?} {:?}",
        id,
        outcome.status,
        outcome.error,
        outcome.blockers
    );
    // A client may have attached, or run code, meanwhile
    let busy = outcome.blockers.iter().flatten().any(|b| b.kind == "busy");
    if stop_blocked && !busy && is_detached_for(&session, after).await {
        log::warn!("[session {}] Stopping; its data is lost", id);
        stop(&session).await;
    }
}

/// Whether any session's kernel is running.
pub async fn any_running(sessions: &[KernelSession]) -> bool {
    for session in sessions {
        if is_running(session.state.read().await.status) {
            return true;
        }
    }
    false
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

/// Update `result` with the outcomes of a later pass.
fn merge(result: &mut models::SuspendAllResult, later: models::SuspendAllResult) {
    for r in later.results {
        match result
            .results
            .iter_mut()
            .find(|f| f.session_id == r.session_id)
        {
            Some(first) => *first = r,
            None => result.results.push(r),
        }
    }
    result.cancelled = later.cancelled;
}

/// Suspend what can be saved (best effort) before the server exits, adding to
/// the `result` of earlier passes. A session that failed is not retried, since
/// that could delay the exit by its timeouts.
///
/// The exit stops child processes whether or not their session is saved, so
/// they don't block. Their sessions wait until a client can no longer cancel
/// the exit.
async fn suspend_before_exit(
    op: &Operation,
    req: &models::SuspendAll,
    mut result: models::SuspendAllResult,
) -> models::SuspendAllResult {
    loop {
        let last = !op.cancellable.load(SeqCst);
        if last {
            op.commit();
        }
        let targets = unfailed_targets(op, req, &result).await;
        let (_, pass) = suspend_all(op, req, targets, last).await;
        merge(&mut result, pass);
        if last || op.cancelled.load(SeqCst) {
            return result;
        }
        // Sessions may have started, or started running code, during the pass
        let mut again = false;
        if op.waits_for_busy() {
            for session in unfailed_targets(op, req, &result).await {
                again |= session.will_be_idle().await;
            }
        }
        if !again && !op.commit() {
            return result;
        }
    }
}

async fn unfailed_targets(
    op: &Operation,
    req: &models::SuspendAll,
    result: &models::SuspendAllResult,
) -> Vec<KernelSession> {
    let mut targets = targets(op, req).await;
    targets.retain(|s| {
        !result
            .results
            .iter()
            .any(|r| r.status == Outcome::Failed && r.session_id == s.connection.session_id)
    });
    targets
}

/// The sessions `req` names, or every running one.
async fn targets(op: &Operation, req: &models::SuspendAll) -> Vec<KernelSession> {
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
    targets
}

/// Suspend `targets`. Strict mode refuses (returning `false`) if any session
/// has blockers; best effort suspends what it can.
async fn suspend_all(
    op: &Operation,
    req: &models::SuspendAll,
    targets: Vec<KernelSession>,
    allow_child_processes: bool,
) -> (bool, models::SuspendAllResult) {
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

/// Suspend one session and wait for the outcome. If someone else is already
/// suspending it, wait for that first.
async fn suspend_and_wait(
    op: &Operation,
    session: &KernelSession,
    req: &models::SuspendSession,
) -> models::SessionSuspendResult {
    let mut waiting = false;
    loop {
        if op.cancelled.load(SeqCst) {
            return result(session, Outcome::Cancelled);
        }
        let attempt = session.suspend(req).await;
        if matches!(&attempt, Ok(check) if check.blockers.is_empty()) {
            break;
        }
        let status = session.state.read().await.status;
        if status == models::Status::Suspended {
            return result(session, Outcome::Suspended);
        }
        if status == models::Status::Suspending
            || (op.waits_for_busy() && session.will_be_idle().await)
        {
            if !waiting {
                log::info!(
                    "[session {}] The session is {}; suspending it when it is idle",
                    session.connection.session_id,
                    status
                );
                waiting = true;
            }
            tokio::time::sleep(POLL).await;
            continue;
        }
        match attempt {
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
        // Attaching doesn't cancel a suspend the user asked for
        if !cancel_sent && op.cancelled.load(SeqCst) && req.reason != SuspendReason::User {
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
