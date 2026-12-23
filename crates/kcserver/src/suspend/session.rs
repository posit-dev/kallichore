//
// session.rs
//
// Copyright (C) 2026 Posit Software, PBC. All rights reserved.
// Licensed under the Elastic License 2.0. See LICENSE.txt for license information.
//
//

//! Suspending one session (protocol spec section 4.1).

use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use chrono::Utc;
use kallichore_api::models;
use kcshared::{
    jupyter_message::{JupyterChannel, JupyterMessage, JupyterMessageHeader},
    kernel_message::{KernelMessage, SuspendFailure},
    websocket_message::WebsocketMessage,
};
use serde_json::json;
use tokio::sync::Notify;

use super::store::{dir_size, disk_space, RecordState, SessionRecord};
use super::{blocker, store, SuspendError};
use crate::kernel_session::{make_message_id, KernelSession};
use crate::kernel_state::KernelState;

const CHECK_TIMEOUT: Duration = Duration::from_secs(10);
const SAFE_POINT_TIMEOUT: Duration = Duration::from_secs(15);
const STALL_TIMEOUT: Duration = Duration::from_secs(300);
const CANCEL_TIMEOUT: Duration = Duration::from_secs(30);
const EXIT_TIMEOUT: Duration = Duration::from_secs(10);
const SIZE_POLL: Duration = Duration::from_secs(5);
const NO_ROOM: &str = "The session does not fit in the space left for suspended sessions";

/// Whether the kernel can be suspended at all: it advertises the feature and
/// we started it (adopted kernels cannot be restarted).
pub fn supports_suspend(state: &KernelState) -> bool {
    state.process_id.is_some()
        && state.kernel_info.as_ref().is_some_and(|info| {
            info["supported_features"]
                .as_array()
                .is_some_and(|f| f.iter().any(|v| v == "suspend"))
        })
}

fn failure(error: impl Into<String>, blockers: Vec<models::Blocker>) -> SuspendFailure {
    SuspendFailure {
        error: error.into(),
        blockers,
    }
}

fn blockers_of(content: &serde_json::Value) -> Vec<models::Blocker> {
    serde_json::from_value(content["blockers"].clone()).unwrap_or_default()
}

fn unserializable_of(req: &models::SuspendSession) -> &'static str {
    match req
        .unserializable
        .unwrap_or_else(|| super::policy::settings().unserializable)
    {
        models::UnserializableAction::Block => "block",
        models::UnserializableAction::Skip => "skip",
    }
}

/// Describe processes by name and PID, summarizing all but the first few.
fn describe_processes(pids: &[u32]) -> Vec<String> {
    const MAX_DESCRIBED: usize = 5;
    let mut described: Vec<String> = pids
        .iter()
        .take(MAX_DESCRIBED)
        .map(|&pid| match crate::process_tree::process_name(pid) {
            Some(name) => format!("{} [PID {}]", name, pid),
            None => format!("PID {}", pid),
        })
        .collect();
    if pids.len() > MAX_DESCRIBED {
        described.push(format!("and {} more", pids.len() - MAX_DESCRIBED));
    }
    described
}

impl KernelSession {
    /// Check whether the session can be suspended now, without changing it.
    pub async fn suspend_check(
        &self,
        req: &models::SuspendSession,
    ) -> Result<models::SuspendCheck, SuspendError> {
        let store = store().ok_or(SuspendError::Disabled)?;
        let id = &self.connection.session_id;
        let mut check = models::SuspendCheck {
            blockers: vec![],
            estimate_bytes: None,
            object_count: None,
        };
        let (pid, startup_processes) = {
            let state = self.state.read().await;
            match state.status {
                models::Status::Suspending => {
                    return Err(SuspendError::InvalidState(
                        "The session is already being suspended".into(),
                    ))
                }
                models::Status::Suspended => {
                    return Err(SuspendError::InvalidState(
                        "The session is already suspended".into(),
                    ))
                }
                _ => {}
            }
            if !supports_suspend(&state) || store.session_dir(id).is_err() {
                check.blockers.push(blocker(
                    "unsupported",
                    "This session does not support suspend",
                ));
                return Ok(check);
            }
            if running_code(&state) {
                check
                    .blockers
                    .push(blocker("busy", format!("The session is {}", state.status)));
                return Ok(check);
            }
            (
                state.process_id.unwrap_or(0),
                state.startup_processes.clone(),
            )
        };

        if !req.allow_child_processes.unwrap_or(false) {
            let mut children: Vec<u32> = crate::process_tree::get_process_tree(id, pid)
                .difference(&startup_processes)
                .copied()
                .collect();
            if !children.is_empty() {
                children.sort_unstable();
                check.blockers.push(models::Blocker {
                    objects: Some(describe_processes(&children)),
                    ..blocker(
                        "child_processes",
                        format!(
                            "The session has {} child process{}, which will be stopped",
                            children.len(),
                            if children.len() == 1 { "" } else { "es" }
                        ),
                    )
                });
            }
        }

        let reply = self
            .control_request(
                "suspend_request",
                json!({ "version": 1, "action": "check", "unserializable": unserializable_of(req) }),
                CHECK_TIMEOUT,
            )
            .await
            .map_err(|e| SuspendError::Failed(format!("Suspend check failed: {}", e)))?;
        let kernel_blockers = blockers_of(&reply);
        if reply["status"] == "error" && kernel_blockers.is_empty() {
            check.blockers.push(blocker(
                "other",
                reply["error"]
                    .as_str()
                    .unwrap_or("The kernel cannot be suspended"),
            ));
        }
        check.blockers.extend(kernel_blockers);
        let estimate = reply["estimate_bytes"].as_u64().unwrap_or(0);
        check.estimate_bytes = Some(estimate as i64);
        check.object_count = reply["object_count"].as_i64();

        let used = store.used_bytes();
        let max_bytes = store.max_bytes();
        if max_bytes > 0 && used + estimate > max_bytes {
            check.blockers.push(blocker(
                "cache_full",
                format!(
                    "The session needs about {} bytes but the suspend cache has {} of {} bytes free",
                    estimate,
                    max_bytes.saturating_sub(used),
                    max_bytes
                ),
            ));
        }
        if let Some(disk) =
            disk_space(store.root()).filter(|d| d.free_bytes < estimate + estimate / 20)
        {
            check.blockers.push(blocker(
                "disk_full",
                format!(
                    "The session needs about {} bytes but {} has {} bytes {}",
                    estimate,
                    disk.source,
                    disk.free_bytes,
                    if disk.quota {
                        "left in the disk quota"
                    } else {
                        "free"
                    }
                ),
            ));
        }
        Ok(check)
    }

    /// Whether the session is running code (or being suspended) and can be
    /// suspended when that ends, which takes no client and a kernel that
    /// responds.
    pub(super) async fn will_be_idle(&self) -> bool {
        let state = self.state.read().await;
        running_code(&state)
            && supports_suspend(&state)
            && store().is_some_and(|s| s.session_dir(&self.connection.session_id).is_ok())
            && state.status != models::Status::Offline
            && !state.awaiting_input
    }

    /// Start suspending the session. Returns the check; when it has blockers
    /// nothing was started. The outcome arrives as a status change to
    /// `suspended`, or a `SuspendFailed` message.
    pub async fn suspend(
        &self,
        req: &models::SuspendSession,
    ) -> Result<models::SuspendCheck, SuspendError> {
        let mut check = self.suspend_check(req).await?;
        if !check.blockers.is_empty() {
            return Ok(check);
        }
        let store = store().ok_or(SuspendError::Disabled)?;
        let id = self.connection.session_id.clone();
        let cancel = Arc::new(Notify::new());

        // Enter `suspending` only if nothing started meanwhile
        {
            let mut state = self.state.write().await;
            if running_code(&state) {
                check
                    .blockers
                    .push(blocker("busy", format!("The session is {}", state.status)));
                return Ok(check);
            }
            state
                .set_status(models::Status::Suspending, Some("suspend".to_string()))
                .await;
            state.suspend_info = Some(models::SuspendInfo::new(req.reason));
            state.suspend_cancel = Some(cancel.clone());
            state.suspend_failure = None;
        }

        let record = match self.begin_record(&store, &id, req.reason).await {
            Ok(record) => record,
            Err(e) => {
                self.end_failed_suspend(failure(e.to_string(), vec![]), true)
                    .await;
                return Err(e);
            }
        };
        let budget = store.budget();
        let unserializable = unserializable_of(req);
        let session = self.clone();
        tokio::spawn(async move {
            session
                .run_suspend(record, budget, unserializable, cancel)
                .await
        });
        Ok(check)
    }

    /// Ask a suspend in progress to stop.
    pub async fn cancel_suspend(&self) -> Result<(), SuspendError> {
        let state = self.state.read().await;
        match (&state.suspend_cancel, state.status) {
            (Some(cancel), models::Status::Suspending) => {
                cancel.notify_one();
                Ok(())
            }
            _ => Err(SuspendError::InvalidState(
                "The session is not being suspended".into(),
            )),
        }
    }

    /// Lock the session in the store and record it as `suspending` in a new
    /// kernel directory.
    async fn begin_record(
        &self,
        store: &store::SuspendStore,
        id: &str,
        reason: models::SuspendReason,
    ) -> Result<SessionRecord, SuspendError> {
        store.acquire(id).map_err(|e| match e {
            store::StoreError::InUse { .. } => SuspendError::InvalidState(e.to_string()),
            e => e.into(),
        })?;
        let existing = store
            .load(id)
            .ok()
            .filter(|r| r.state == RecordState::Resuming);
        let previous = existing.as_ref().map(|r| r.kernel_dir.clone());
        let kernel_dir = match store.create_generation(id, previous.as_deref()) {
            Ok(dir) => dir,
            Err(e) => {
                if existing.is_none() {
                    store.release(id);
                }
                return Err(e.into());
            }
        };

        #[cfg_attr(target_os = "windows", allow(unused_mut))]
        let mut state = self.state.write().await;
        #[cfg(not(target_os = "windows"))]
        state.poll_working_dir().await;
        let mut launch = self.model.clone();
        launch.env = state.env_vars.clone();
        launch.working_directory = state.working_directory.clone();
        launch.client_metadata = None;
        let last_used = Utc::now()
            - state
                .idle_since
                .map(|i| chrono::Duration::from_std(i.elapsed()).unwrap_or_default())
                .unwrap_or_default();
        let record = SessionRecord {
            version: 1,
            session_id: id.to_string(),
            state: RecordState::Suspending,
            reason,
            workspace_id: existing
                .as_ref()
                .map_or(self.model.workspace_key.clone(), |r| r.workspace_id.clone()),
            instance_id: store.instance_id.clone(),
            client_metadata: existing
                .as_ref()
                .map_or(state.client_metadata.clone(), |r| {
                    r.client_metadata.clone()
                }),
            language: launch.language.clone(),
            display_name: launch.display_name.clone(),
            session_mode: launch.session_mode,
            notebook_uri: launch.notebook_uri.clone(),
            launch,
            input_prompt: state.input_prompt.clone(),
            continuation_prompt: state.continuation_prompt.clone(),
            kernel_info: state.kernel_info.clone().unwrap_or_default(),
            created: existing.as_ref().map_or(self.started, |r| r.created),
            last_used,
            suspended_at: None,
            kernel_dir,
            previous_kernel_dir: previous,
            disk_bytes: 0,
            memory_bytes_at_suspend: state.resource_usage.as_ref().map(|u| u.memory_bytes as u64),
            object_count: 0,
            skipped: vec![],
            resume_attempts: existing.as_ref().map_or(0, |r| r.resume_attempts),
            last_error: None,
            restore: state.restore.clone(),
            extra: existing.map(|r| r.extra).unwrap_or_default(),
        };
        drop(state);
        store.save(&record)?;
        Ok(record)
    }

    async fn run_suspend(
        self,
        record: SessionRecord,
        budget: Option<(u64, &'static str)>,
        unserializable: &'static str,
        cancel: Arc<Notify>,
    ) {
        let store = store().expect("suspend store");
        let dir = match store.kernel_path(&record.session_id, &record.kernel_dir) {
            Ok(dir) => dir,
            Err(e) => {
                self.abort_suspend(&record, failure(e.to_string(), vec![]))
                    .await;
                return;
            }
        };
        match self
            .watch_suspend(&dir, budget, unserializable, cancel)
            .await
        {
            Ok(complete) => self.finish_suspend(&record, &dir, complete).await,
            Err(f) => self.abort_suspend(&record, f).await,
        }
    }

    /// Send `suspend_request{start}` and follow it to its end.
    async fn watch_suspend(
        &self,
        dir: &Path,
        budget: Option<(u64, &'static str)>,
        unserializable: &str,
        cancel: Arc<Notify>,
    ) -> Result<serde_json::Value, SuspendFailure> {
        let (msg_id, mut rx) = self
            .control_send(
                "suspend_request",
                json!({
                    "version": 1, "action": "start", "path": dir,
                    "max_bytes": budget.map(|(bytes, _)| bytes), "unserializable": unserializable,
                }),
            )
            .await
            .map_err(|e| failure(e.to_string(), vec![]))?;

        let begun = Instant::now();
        let mut started = false;
        let mut last_activity = Instant::now();
        let mut last_size = 0;
        let mut cancel_reason: Option<SuspendFailure> = None;
        let mut cancel_deadline: Option<Instant> = None;
        let mut tick = tokio::time::interval(SIZE_POLL);
        tick.tick().await;

        let result = loop {
            tokio::select! {
                msg = rx.recv() => {
                    let Some(msg) = msg else {
                        break Err(failure("The kernel exited while suspending", vec![]));
                    };
                    last_activity = Instant::now();
                    if cancel_deadline.is_some() {
                        cancel_deadline = Some(last_activity + CANCEL_TIMEOUT);
                    }
                    let content = &msg.content;
                    match msg.header.msg_type.as_str() {
                        "suspend_reply" if content["status"] == "error" => {
                            break Err(failure(
                                content["error"].as_str().unwrap_or("The kernel refused to suspend"),
                                blockers_of(content),
                            ));
                        }
                        "suspend_progress" => {
                            started = true;
                            if let Some(info) = self.state.write().await.suspend_info.as_mut() {
                                info.progress = Some(content.clone());
                            }
                            self.notify(KernelMessage::SuspendProgress(content.clone())).await;
                        }
                        "suspend_complete" => match content["status"].as_str() {
                            Some("ok") => break Ok(content.clone()),
                            Some("cancelled") => {
                                break Err(cancel_reason
                                    .take()
                                    .unwrap_or_else(|| failure("The suspend was cancelled", vec![])))
                            }
                            _ => {
                                let error = content["error"].as_str().unwrap_or("The kernel failed to suspend");
                                let mut blockers = blockers_of(content);
                                if let Some((_, kind)) = budget.filter(|_| blockers.is_empty() && error == "max_bytes_exceeded") {
                                    blockers.push(blocker(kind, NO_ROOM));
                                }
                                break Err(failure(error, blockers))
                            }
                        },
                        _ => {}
                    }
                }
                _ = cancel.notified(), if cancel_deadline.is_none() => {
                    self.send_suspend_cancel().await;
                    cancel_deadline = Some(Instant::now() + CANCEL_TIMEOUT);
                }
                _ = tick.tick() => {
                    let now = Instant::now();
                    if let Some(deadline) = cancel_deadline {
                        if now > deadline {
                            let mut f = cancel_reason.take().unwrap_or_else(|| failure("", vec![]));
                            f.error = format!("{} The kernel did not respond to cancel.", f.error).trim().to_string();
                            break Err(f);
                        }
                        continue;
                    }
                    let size = dir_size(dir);
                    if size > last_size {
                        last_size = size;
                        last_activity = now;
                    }
                    cancel_reason = if !started && now - begun > SAFE_POINT_TIMEOUT {
                        Some(failure(
                            "The kernel did not start saving",
                            vec![blocker("busy", "The session is busy")],
                        ))
                    } else if let Some((_, kind)) = budget.filter(|(bytes, _)| size > *bytes) {
                        Some(failure("max_bytes_exceeded", vec![blocker(kind, NO_ROOM)]))
                    } else if now - last_activity > STALL_TIMEOUT {
                        Some(failure("The suspend stalled", vec![]))
                    } else {
                        None
                    };
                    if cancel_reason.is_some() {
                        self.send_suspend_cancel().await;
                        cancel_deadline = Some(now + CANCEL_TIMEOUT);
                    }
                }
            }
        };
        self.control_forget(&msg_id).await;
        result
    }

    async fn send_suspend_cancel(&self) {
        if let Ok((msg_id, _)) = self
            .control_send(
                "suspend_request",
                json!({ "version": 1, "action": "cancel" }),
            )
            .await
        {
            self.control_forget(&msg_id).await;
        }
    }

    /// The kernel saved its state: answer held executions, stop the kernel
    /// and record the session as suspended.
    async fn finish_suspend(
        &self,
        record: &SessionRecord,
        dir: &Path,
        complete: serde_json::Value,
    ) {
        let store = store().expect("suspend store");
        let id = &record.session_id;
        let disk_bytes = dir_size(dir);

        // The state is saved: record it before the kernel goes, so the
        // session is complete as soon as clients see it suspended. Until the
        // exit the session is still `suspending` here, which keeps this
        // server from acting on the record.
        let result = store.update(id, |r| {
            r.state = RecordState::Suspended;
            r.suspended_at = Some(Utc::now());
            r.disk_bytes = disk_bytes;
            r.object_count = complete["object_count"].as_u64().unwrap_or(0);
            r.skipped = serde_json::from_value(complete["skipped"].clone()).unwrap_or_default();
            r.previous_kernel_dir = None;
            r.restore = None;
        });
        let suspended = match result {
            Ok(r) => r,
            // The kernel no longer runs code once it has saved, so it goes
            // either way; the snapshot cannot be used without its record
            Err(e) => {
                let error = format!("Failed to record the suspend: {}", e);
                log::error!("[session {}] {}", id, error);
                self.stop_kernel().await;
                self.abort_suspend(record, failure(error, vec![])).await;
                return;
            }
        };
        if let Some(previous) = &record.previous_kernel_dir {
            if let Ok(path) = store.kernel_path(id, previous) {
                let _ = store.remove_dir(&path);
            }
        }
        store.release(id);
        {
            let mut state = self.state.write().await;
            state.suspend_info = Some(suspended.suspend_info());
            state.suspend_exit_expected = true;
            let held: Vec<JupyterMessage> = state.execution_queue.pending.drain(..).collect();
            for msg in held {
                state.refuse_if_suspended(&msg);
            }
        }

        self.stop_kernel().await;

        let mut state = self.state.write().await;
        state.suspend_cancel = None;
        state.restore = None;
        // The exit normally leaves the session suspended already
        if state.status != models::Status::Suspended {
            state
                .set_status(models::Status::Suspended, Some("suspended".into()))
                .await;
        }
    }

    /// Stop the kernel: ask it to shut down, then kill it if it is still there
    /// after 10 seconds.
    pub async fn stop_kernel(&self) {
        let exited = self.exit_event.notified();
        if matches!(
            self.state.read().await.status,
            models::Status::Exited | models::Status::Suspended | models::Status::Uninitialized
        ) {
            return;
        }
        let _ = self.shutdown().await;
        if tokio::time::timeout(EXIT_TIMEOUT, exited).await.is_ok() {
            return;
        }
        log::warn!(
            "[session {}] Kernel did not exit after shutdown; killing it",
            self.connection.session_id
        );
        self.kill_kernel().await;
    }

    /// Kill the kernel process, if there is one, and wait for it to exit. Its
    /// descendants go too, since the process may be a launcher for the kernel.
    pub async fn kill_kernel(&self) {
        let exited = self.exit_event.notified();
        // Read first, so that the lock isn't held while waiting for the exit
        let pid = self.state.read().await.process_id;
        if let Some(pid) = pid {
            for pid in crate::process_tree::get_process_tree(&self.connection.session_id, pid) {
                crate::process_control::terminate(pid);
            }
            let _ = tokio::time::timeout(EXIT_TIMEOUT, exited).await;
        }
    }

    /// The suspend failed or was cancelled: delete what was written and give
    /// the session back.
    async fn abort_suspend(&self, record: &SessionRecord, f: SuspendFailure) {
        let store = store().expect("suspend store");
        let id = &record.session_id;
        let (alive, restored) = {
            let state = self.state.read().await;
            let alive = state.status == models::Status::Suspending;
            (alive, alive && state.restore.is_none())
        };
        log::info!("[session {}] Suspend failed: {}", id, f.error);
        if let Ok(path) = store.kernel_path(id, &record.kernel_dir) {
            let _ = store.remove_dir(&path);
        }
        let mut info = None;
        match &record.previous_kernel_dir {
            // Still restoring from the previous generation
            Some(previous) if !restored => {
                let result = store.update(id, |r| {
                    r.kernel_dir = previous.clone();
                    r.previous_kernel_dir = None;
                    if alive {
                        r.state = RecordState::Resuming;
                    } else {
                        r.state = RecordState::Suspended;
                        r.restore = None;
                        r.last_error = Some(f.error.clone());
                    }
                });
                if !alive {
                    store.release(id);
                }
                info = result.ok().map(|r| r.suspend_info());
            }
            // Nothing saved, or the restore finished during the suspend
            _ => {
                if let Err(e) = store.delete(id) {
                    log::warn!("[session {}] Failed to delete suspend data: {}", id, e);
                }
            }
        }
        if !alive {
            let mut state = self.state.write().await;
            state.suspend_cancel = None;
            state.suspend_info = info;
            if record.previous_kernel_dir.is_some() {
                state.restore = None;
            }
            state.suspend_failure = Some(f.clone());
            drop(state);
            self.notify(KernelMessage::SuspendFailed(f)).await;
            return;
        }
        self.end_failed_suspend(f, false).await;
        if record.previous_kernel_dir.is_some() {
            self.state.write().await.suspend_info = info;
        }
    }

    /// Return a session whose suspend failed to idle and run what it held.
    async fn end_failed_suspend(&self, f: SuspendFailure, release_store: bool) {
        if release_store {
            if let Some(store) = store() {
                store.release(&self.connection.session_id);
            }
        }
        let held = {
            let mut state = self.state.write().await;
            state.suspend_cancel = None;
            state.suspend_info = None;
            state.suspend_failure = Some(f.clone());
            state
                .set_status(models::Status::Idle, Some("suspend ended".into()))
                .await;
            state.execution_queue.active = None;
            state.execution_queue.pending.pop_front()
        };
        // The proxy runs the first held execution now and the rest on idle
        if let Some(msg) = held {
            let _ = self.ws_zmq_tx.send(msg).await;
        }
        self.notify(KernelMessage::SuspendFailed(f)).await;
    }

    pub(crate) async fn notify(&self, msg: KernelMessage) {
        let _ = self.ws_json_tx.send(WebsocketMessage::Kernel(msg)).await;
    }
}

/// What an execute request the session can no longer run gets, as if the
/// kernel had refused it: an `execute_reply` with `SessionSuspended`, then
/// idle.
pub(crate) fn suspended_replies(request: &JupyterMessage) -> [JupyterMessage; 2] {
    let parent = Some(request.header.clone());
    let reply = JupyterMessage {
        header: JupyterMessageHeader {
            msg_id: make_message_id(),
            msg_type: "execute_reply".to_string(),
        },
        parent_header: parent.clone(),
        channel: JupyterChannel::Shell,
        content: json!({
            "status": "error", "ename": "SessionSuspended",
            "evalue": "The session was suspended", "traceback": [], "execution_count": 0,
        }),
        metadata: json!({}),
        buffers: vec![],
    };
    let idle = JupyterMessage {
        header: JupyterMessageHeader {
            msg_id: make_message_id(),
            msg_type: "status".to_string(),
        },
        parent_header: parent,
        channel: JupyterChannel::IOPub,
        content: json!({ "execution_state": "idle" }),
        metadata: json!({}),
        buffers: vec![],
    };
    [reply, idle]
}

/// Whether the session is running or about to run code, or is not running
/// at all. Busy handling a comm or other request does not count: a kernel
/// suspends between requests.
fn running_code(state: &KernelState) -> bool {
    let executing = state.status == models::Status::Busy
        && state.busy_reason.as_deref() == Some("execute_request");
    !matches!(state.status, models::Status::Idle | models::Status::Busy)
        || executing
        || !queue_empty(state)
}

fn queue_empty(state: &KernelState) -> bool {
    state.execution_queue.active.is_none() && state.execution_queue.pending.is_empty()
}
