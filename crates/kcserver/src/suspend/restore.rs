//
// restore.rs
//
// Copyright (C) 2026 Posit Software, PBC. All rights reserved.
// Licensed under the Elastic License 2.0. See LICENSE.txt for license information.
//
//

//! Resuming a suspended session (protocol spec section 4.2).

use std::time::Duration;

use kallichore_api::models::{self, RestoreProgressState as Progress, StartupError};
use kcshared::{jupyter_message::JupyterMessage, kernel_message::KernelMessage};
use serde_json::json;
use tokio::sync::{mpsc, oneshot};

use super::store::{RecordState, SessionRecord};
use super::SuspendError;
use crate::kernel_connection::KernelConnection;
use crate::kernel_session::KernelSession;

const PREPARE_TIMEOUT: Duration = Duration::from_secs(300);
const CONTROL_TIMEOUT: Duration = Duration::from_secs(10);

pub enum ResumeError {
    Startup(StartupError),
    Failed(SuspendError),
}

/// A session as listed from its store record alone, with no kernel.
pub fn active_session(record: &SessionRecord) -> models::ActiveSession {
    let launch = &record.launch;
    let status = match record.state {
        RecordState::Suspending => models::Status::Suspending,
        _ => models::Status::Suspended,
    };
    models::ActiveSession {
        session_id: record.session_id.clone(),
        argv: launch.argv.clone(),
        process_id: None,
        username: launch.username.clone(),
        display_name: record.display_name.clone(),
        language: record.language.clone(),
        interrupt_mode: launch.interrupt_mode,
        initial_env: None,
        connected: false,
        started: record.created,
        session_mode: record.session_mode,
        working_directory: launch.working_directory.clone(),
        notebook_uri: record.notebook_uri.clone(),
        input_prompt: record.input_prompt.clone(),
        continuation_prompt: record.continuation_prompt.clone(),
        execution_queue: models::ExecutionQueue::new(0, vec![]),
        status,
        kernel_info: record.kernel_info.clone(),
        resource_usage: None,
        idle_seconds: 0,
        busy_seconds: 0,
        socket_path: None,
        history: None,
        can_suspend: Some(false),
        workspace_key: record.workspace_id.clone(),
        instance_id: record.instance_id.clone(),
        client_metadata: record.client_metadata.clone(),
        suspend: Some(record.suspend_info()),
        restore: None,
    }
}

impl KernelSession {
    /// A copy of this session that launches with `model`, sharing its state
    /// and its client channels.
    pub async fn relaunch(
        &self,
        model: models::NewSession,
    ) -> Result<KernelSession, anyhow::Error> {
        let connection = KernelConnection::from_session(
            &model,
            self.connection.key.clone().unwrap_or_default(),
        )?;
        {
            let mut state = self.state.write().await;
            // Messages for the old kernel that it never read
            while let Ok(msg) = self.ws_zmq_rx.try_recv() {
                state.refuse_if_suspended(&msg);
            }
            state.env_vars = model.env.clone();
            state.working_directory = model.working_directory.clone();
            state.input_prompt = model.input_prompt.clone();
            state.continuation_prompt = model.continuation_prompt.clone();
            state.client_metadata = model.client_metadata.clone();
        }
        Ok(KernelSession {
            argv: model.argv.clone(),
            model,
            connection,
            ..self.clone()
        })
    }

    /// Start a kernel for a suspended session whose record is `resuming`
    /// and locked, and have it restore its state.
    pub async fn resume(
        &self,
        record: SessionRecord,
        background: bool,
    ) -> Result<models::ResumeResult, ResumeError> {
        let store = super::store().ok_or(ResumeError::Failed(SuspendError::Disabled))?;
        let id = record.session_id.clone();
        {
            let mut state = self.state.write().await;
            state.restore = Some(models::RestoreProgress::new(
                Progress::Preparing,
                0,
                0,
                0,
                0,
                0,
            ));
            state.suspend_info = Some(record.suspend_info());
            state.suspend_failure = None;
        }
        super::policy::on_attach(&self.state).await;

        if let Err(e) = self.start().await {
            self.stop_kernel().await;
            self.resume_failed(&e.error.message).await;
            return Err(ResumeError::Startup(e));
        }

        let fail = |e: String| ResumeError::Failed(SuspendError::Failed(e));
        let sent = match store.kernel_path(&id, &record.kernel_dir) {
            Ok(path) => self
                .control_send(
                    "restore_request",
                    json!({ "version": 1, "action": "prepare", "path": path }),
                )
                .await
                .map_err(|e| e.to_string()),
            Err(e) => Err(e.to_string()),
        };
        let (msg_id, rx) = match sent {
            Ok(sent) => sent,
            Err(e) => {
                self.stop_kernel().await;
                self.resume_failed(&e).await;
                return Err(fail(e));
            }
        };
        let (reply_tx, reply_rx) = oneshot::channel();
        let session = self.clone();
        let kernel_dir = record.kernel_dir.clone();
        tokio::spawn(async move {
            session
                .watch_restore(msg_id, rx, kernel_dir, reply_tx)
                .await
        });

        let reply = match tokio::time::timeout(PREPARE_TIMEOUT, reply_rx).await {
            Ok(Ok(reply)) => reply,
            Ok(Err(_)) => return Err(fail("The kernel exited while preparing to restore".into())),
            Err(_) => {
                self.record_error(&id, "The kernel did not finish preparing to restore");
                self.stop_kernel().await;
                return Err(fail(
                    "The kernel did not finish preparing to restore".into(),
                ));
            }
        };
        if reply["status"] == "error" {
            let error = reply["error"]
                .as_str()
                .unwrap_or("The kernel could not restore the session")
                .to_string();
            self.record_error(&id, &error);
            self.stop_kernel().await;
            return Err(fail(error));
        }

        {
            let mut state = self.state.write().await;
            if let Some(restore) = state.restore.as_mut() {
                restore.total_bytes = reply["total_bytes"].as_i64().unwrap_or(0);
                restore.total_objects = reply["total_objects"].as_i64().unwrap_or(0);
                restore.loaded_bytes = restore
                    .loaded_bytes
                    .max(reply["loaded_bytes"].as_i64().unwrap_or(0));
                restore.loaded_objects = restore
                    .loaded_objects
                    .max(reply["loaded_objects"].as_i64().unwrap_or(0));
                if restore.state == Progress::Preparing {
                    restore.state = Progress::Paused;
                }
            }
        }
        if background {
            let load = models::RestoreAction::new(models::RestoreActionAction::Load);
            if let Err(e) = self.restore_control(&load).await {
                // Nothing to load if the restore already finished
                if self.state.read().await.restore.is_some() {
                    return Err(ResumeError::Failed(e));
                }
            }
        }

        let state = self.state.read().await;
        let restore = state
            .restore
            .clone()
            .unwrap_or_else(|| models::RestoreProgress::new(Progress::Complete, 0, 0, 0, 0, 0));
        Ok(models::ResumeResult {
            kernel_info: state.kernel_info.clone().unwrap_or_default(),
            restore,
            warnings: serde_json::from_value(reply["warnings"].clone()).ok(),
        })
    }

    /// Send `load`, `pause` or `discard` to a session that is restoring.
    pub async fn restore_control(&self, req: &models::RestoreAction) -> Result<(), SuspendError> {
        {
            let state = self.state.read().await;
            if state.restore.is_none() || state.process_id.is_none() {
                return Err(SuspendError::InvalidState(
                    "The session is not restoring".into(),
                ));
            }
        }
        let mut content = json!({ "version": 1, "action": req.action.to_string() });
        if let Some(names) = &req.names {
            content["names"] = json!(names);
        }
        let reply = self
            .control_request("restore_request", content, CONTROL_TIMEOUT)
            .await
            .map_err(|e| SuspendError::Failed(e.to_string()))?;
        if reply["status"] == "error" {
            return Err(SuspendError::Failed(
                reply["error"]
                    .as_str()
                    .unwrap_or("restore request failed")
                    .to_string(),
            ));
        }
        let mut state = self.state.write().await;
        if let Some(restore) = state.restore.as_mut() {
            match req.action {
                models::RestoreActionAction::Load if restore.state != Progress::Complete => {
                    restore.state = Progress::Loading;
                    restore.pause_reason = None;
                }
                models::RestoreActionAction::Pause if restore.state != Progress::Complete => {
                    restore.state = Progress::Paused;
                    restore.pause_reason = Some(models::RestoreProgressPauseReason::User);
                }
                _ => {}
            }
        }
        Ok(())
    }

    /// Follow everything parented to `prepare` for the life of the restore.
    async fn watch_restore(
        self,
        msg_id: String,
        mut rx: mpsc::UnboundedReceiver<JupyterMessage>,
        kernel_dir: String,
        reply_tx: oneshot::Sender<serde_json::Value>,
    ) {
        let mut reply_tx = Some(reply_tx);
        let mut current: Option<String> = None;
        // The reply and IOPub travel on different sockets, so completion can
        // arrive first
        let mut complete = false;
        while let Some(msg) = rx.recv().await {
            let content = &msg.content;
            match msg.header.msg_type.as_str() {
                "restore_reply" => {
                    if let Some(tx) = reply_tx.take() {
                        let _ = tx.send(content.clone());
                    }
                }
                "restore_progress" => {
                    let name = content["name"].as_str().unwrap_or_default().to_string();
                    let loading = content["state"] == "loading";
                    current = loading.then(|| name.clone());
                    let progress = {
                        let mut state = self.state.write().await;
                        let Some(restore) = state.restore.as_mut() else {
                            continue;
                        };
                        if let Some(v) = content["loaded_bytes"].as_i64() {
                            restore.loaded_bytes = v;
                        }
                        if let Some(v) = content["loaded_objects"].as_i64() {
                            restore.loaded_objects = v;
                        }
                        if let Some(v) = content["failed_objects"].as_i64() {
                            restore.failed_objects = v;
                        }
                        restore.current =
                            loading.then(|| json!({ "name": name, "bytes": content["bytes"] }));
                        restore.clone()
                    };
                    self.notify(KernelMessage::RestoreProgress(progress)).await;
                }
                "restore_complete" => {
                    if content["status"] == "ok" {
                        complete = true;
                    } else {
                        // Partial: keep the snapshot until the failures are dealt with
                        let progress = {
                            let mut state = self.state.write().await;
                            let Some(restore) = state.restore.as_mut() else {
                                continue;
                            };
                            restore.state = Progress::Complete;
                            restore.current = None;
                            if let Some(failed) = content["failed"].as_array() {
                                restore.failed_objects = failed.len() as i64;
                            }
                            restore.clone()
                        };
                        self.notify(KernelMessage::RestoreProgress(progress)).await;
                    }
                }
                _ => {}
            }
            if complete && reply_tx.is_none() {
                self.control_forget(&msg_id).await;
                self.restore_finished().await;
                return;
            }
        }
        // The listener closed: the kernel exited before the restore finished
        self.restore_interrupted(&kernel_dir, current).await;
    }

    /// Every object is loaded, or the session is restarting: the snapshot is
    /// no longer needed.
    pub(crate) async fn restore_finished(&self) {
        let id = &self.connection.session_id;
        // A suspend in progress is writing a new generation next to the
        // snapshot; it removes the snapshot itself
        let suspending = self.state.read().await.status == models::Status::Suspending;
        if let Some(store) = super::store().filter(|_| !suspending) {
            if let Err(e) = store.delete(id) {
                log::warn!("[session {}] Failed to delete restored snapshot: {}", id, e);
            }
        }
        let progress = {
            let mut state = self.state.write().await;
            state.suspend_info = None;
            state.restore.take().map(|mut r| {
                r.state = Progress::Complete;
                r.current = None;
                r.failed_objects = 0;
                r
            })
        };
        if let Some(progress) = progress {
            self.notify(KernelMessage::RestoreProgress(progress)).await;
        }
    }

    /// The kernel exited while restoring from `kernel_dir`: the session is
    /// suspended again, unless a new suspend took the record over.
    async fn restore_interrupted(&self, kernel_dir: &str, current: Option<String>) {
        let Some(store) = super::store() else { return };
        let id = &self.connection.session_id;
        match store.load(id) {
            Ok(r) if r.state == RecordState::Resuming && r.kernel_dir == kernel_dir => {}
            _ => return,
        }
        let partial = self
            .state
            .read()
            .await
            .restore
            .as_ref()
            .is_some_and(|r| r.state == Progress::Complete);
        let error = match (partial, current) {
            (true, _) => "The session ended with objects that could not be restored".to_string(),
            (false, Some(name)) => format!("The kernel exited while restoring {}", name),
            (false, None) => "The kernel exited while restoring".to_string(),
        };
        self.resume_failed(&error).await;
    }

    /// Put the session back in `suspended`, keeping its snapshot.
    async fn resume_failed(&self, error: &str) {
        let id = &self.connection.session_id;
        let Some(store) = super::store() else { return };
        let record = store.update(id, |r| {
            r.state = RecordState::Suspended;
            r.restore = None;
            if r.last_error.is_none() {
                r.last_error = Some(error.to_string());
            }
        });
        store.release(id);
        let mut state = self.state.write().await;
        state.restore = None;
        if let Ok(record) = record {
            state.suspend_info = Some(record.suspend_info());
        }
        if state.status != models::Status::Suspended && state.process_id.is_none() {
            state
                .set_status(models::Status::Suspended, Some(error.to_string()))
                .await;
        }
    }

    fn record_error(&self, id: &str, error: &str) {
        if let Some(store) = super::store() {
            let _ = store.update(id, |r| r.last_error = Some(error.to_string()));
        }
    }
}
