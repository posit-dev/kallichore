//
// kernel_state.rs
//
// Copyright (C) 2024-2025 Posit Software, PBC. All rights reserved.
// Licensed under the Elastic License 2.0. See LICENSE.txt for license information.
//
//

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use async_channel::Sender;
use kallichore_api::models;
use kcshared::{
    jupyter_message::JupyterMessage,
    kernel_message::{KernelMessage, StatusUpdate, SuspendFailure},
    websocket_message::WebsocketMessage,
};
use tokio::sync::mpsc;

use crate::connection_file::ConnectionFile;
use crate::execution_history::ExecutionHistory;
use crate::execution_queue::ExecutionQueue;

#[cfg(not(target_os = "windows"))]
use crate::working_dir::get_process_cwd;

/// The mutable state of the kernel.
///
/// Does not implement the Clone trait; only one instance of the kernel state
/// should exist at a time.
#[derive(Debug)]
pub struct KernelState {
    /// The session ID for this kernel instance.
    pub session_id: String,

    /// The kernel's current status.
    pub status: models::Status,

    /// Whether the kernel is connected to a client.
    pub connected: bool,

    /// The time at which a client last connected or disconnected.
    pub connection_changed: std::time::Instant,

    /// Whether the kernel is currently restarting. This flag triggers an automatic
    /// startup after the kernel exits for restart.
    pub restarting: bool,

    /// The current working directory of the kernel.
    pub working_directory: String,

    /// The set of environment variable actions for startup.
    pub env_vars: Vec<models::VarAction>,

    /// The resolved environment variables for the kernel.
    pub resolved_env: HashMap<String, String>,

    /// The current process ID of the kernel, or None if the kernel is not running.
    pub process_id: Option<u32>,

    /// The kernel's process tree when its sockets came up. Besides the kernel, on
    /// Windows this has its console host, and the interpreter a venv's
    /// `python.exe` launches.
    pub startup_processes: HashSet<u32>,

    /// The execution queue for the kernel.
    pub execution_queue: ExecutionQueue,

    /// The code the kernel has run and what it produced.
    pub history: ExecutionHistory,

    /// The current input prompt.
    pub input_prompt: String,

    /// The current continuation prompt.
    pub continuation_prompt: String,

    /// The time at which the kernel last became idle.
    pub idle_since: Option<std::time::Instant>,

    /// The time at which the kernel last became busy.
    pub busy_since: Option<std::time::Instant>,

    /// A channel on which to send idle nudges
    pub idle_nudge_tx: mpsc::Sender<Option<u32>>,

    /// A channel to publish status updates to the websocket
    ws_json_tx: Sender<WebsocketMessage>,

    /// The connection file for the kernel, or None if not set.
    pub connection_file: Option<ConnectionFile>,

    /// The Unix domain socket path for the current client, if any.
    pub client_socket_path: Option<String>,

    /// The kernel information, as returned by the kernel_info_request message.
    pub kernel_info: Option<serde_json::Value>,

    /// The most recent resource usage measurement for the kernel.
    pub resource_usage: Option<models::ResourceUsage>,

    /// RPC listeners: maps a parent msg_id to a channel that receives
    /// Jupyter messages matching that parent. Used by the execute_code RPC
    /// to collect iopub output and the shell reply without going through
    /// the WebSocket.
    pub rpc_listeners: HashMap<String, mpsc::UnboundedSender<JupyterMessage>>,

    /// IDs of control requests whose IOPub status the kernel may still
    /// publish; that status is not the session's.
    pub control_requests: HashSet<String>,

    /// Suspend details, while suspending or suspended.
    pub suspend_info: Option<models::SuspendInfo>,

    /// Restore progress, from resume until the snapshot is no longer needed.
    pub restore: Option<models::RestoreProgress>,

    /// Signalled to cancel a suspend in progress.
    pub suspend_cancel: Option<Arc<tokio::sync::Notify>>,

    /// Set once the kernel has saved its state, so its exit means suspended.
    pub suspend_exit_expected: bool,

    /// Why the last suspend failed.
    pub suspend_failure: Option<SuspendFailure>,

    /// The message type of the request that last made the kernel busy.
    pub busy_reason: Option<String>,

    /// Whether the kernel is waiting for a client to answer an input request.
    pub awaiting_input: bool,

    /// The client's metadata for the session, which the client can replace.
    pub client_metadata: Option<serde_json::Value>,
}

impl KernelState {
    /// Create a new kernel state.
    pub fn new(
        session: models::NewSession,
        working_directory: String,
        idle_nudge_tx: mpsc::Sender<Option<u32>>,
        ws_json_tx: Sender<WebsocketMessage>,
    ) -> Self {
        KernelState {
            session_id: session.session_id.clone(),
            status: models::Status::Uninitialized,
            working_directory,
            connected: false,
            connection_changed: std::time::Instant::now(),
            restarting: false,
            process_id: None,
            startup_processes: HashSet::new(),
            execution_queue: ExecutionQueue::new(),
            history: ExecutionHistory::default(),
            env_vars: session.env.clone(),
            resolved_env: HashMap::new(),
            input_prompt: session.input_prompt.clone(),
            continuation_prompt: session.continuation_prompt.clone(),
            ws_json_tx,
            idle_nudge_tx,
            idle_since: Some(std::time::Instant::now()),
            busy_since: None,
            connection_file: None,
            client_socket_path: None,
            kernel_info: None,
            resource_usage: None,
            rpc_listeners: HashMap::new(),
            control_requests: HashSet::new(),
            suspend_info: None,
            restore: None,
            suspend_cancel: None,
            suspend_exit_expected: false,
            suspend_failure: None,
            busy_reason: None,
            awaiting_input: false,
            client_metadata: session.client_metadata.clone(),
        }
    }

    async fn nudge_idle(&mut self) {
        if let Err(err) = self.idle_nudge_tx.send(None).await {
            log::error!(
                "[session {}] Failed to send idle nudge: {}",
                self.session_id,
                err
            );
        }
    }

    pub async fn set_connected(&mut self, connected: bool) {
        self.connected = connected;
        self.connection_changed = std::time::Instant::now();
        self.nudge_idle().await;
    }

    /// Set the Unix domain socket path for the current client
    pub fn set_client_socket_path(&mut self, socket_path: Option<String>) {
        self.client_socket_path = socket_path;
    }

    /// Set the kernel information
    pub fn set_kernel_info(&mut self, kernel_info: serde_json::Value) {
        self.kernel_info = Some(kernel_info);
    }

    /// Polls the working directory to see if it's changed.
    ///
    /// If it has, updates state and sends a message to the client. Only supported
    /// on non-Windows platforms.
    #[cfg(not(target_os = "windows"))]
    pub async fn poll_working_dir(&mut self) {
        if self.process_id.is_none() {
            return;
        }

        let working_dir = match get_process_cwd(self.process_id.unwrap()) {
            Ok(dir) => dir,
            Err(err) => {
                log::error!(
                    "[session {}] Failed to get working directory: {}",
                    self.session_id,
                    err
                );
                return;
            }
        };

        let working_dir = working_dir.to_string_lossy().to_string();

        if working_dir != self.working_directory {
            log::debug!(
                "[session {}] Working directory changed: '{}' => '{}'",
                self.session_id,
                self.working_directory,
                working_dir
            );
            let msg =
                WebsocketMessage::Kernel(KernelMessage::WorkingDirChanged(working_dir.clone()));
            self.ws_json_tx.send(msg).await.unwrap();
            self.working_directory = working_dir;
        }
    }

    /// Answer `msg` with `SessionSuspended` if it is an execute request and
    /// the kernel has saved its state (it is exiting or gone). Returns
    /// whether it was answered.
    pub fn refuse_if_suspended(&self, msg: &JupyterMessage) -> bool {
        if msg.header.msg_type != "execute_request"
            || !(self.suspend_exit_expected || self.status == models::Status::Suspended)
        {
            return false;
        }
        for reply in crate::suspend::session::suspended_replies(msg) {
            let _ = self.ws_json_tx.try_send(WebsocketMessage::Jupyter(reply));
        }
        true
    }

    /// The status a kernel's exit leaves the session in: suspended after a
    /// completed suspend or during an unfinished resume, exited otherwise.
    pub fn status_after_exit(&self) -> models::Status {
        if self.suspend_exit_expected || self.restore.is_some() {
            models::Status::Suspended
        } else {
            models::Status::Exited
        }
    }

    /// Set the kernel's status.
    pub async fn set_status(&mut self, status: models::Status, reason: Option<String>) {
        log::debug!(
            "[session {}] status '{}' => '{}' {}",
            self.session_id,
            self.status,
            status,
            match reason {
                Some(ref r) => format!("({})", r),
                None => "".to_string(),
            }
        );

        self.busy_reason = match status {
            models::Status::Busy => reason.clone(),
            _ => None,
        };

        // If the status didn't change, don't perform any side effects or notify the client.
        if self.status == status {
            return;
        }

        // Once the kernel has exited, don't let a late/buffered iopub status
        // message (e.g. the trailing 'idle' a kernel emits while handling a
        // shutdown_request) resurrect it into a running state. Coming back to
        // life only happens via an explicit restart, which moves the status
        // through 'starting' first.
        if matches!(
            self.status,
            models::Status::Exited | models::Status::Suspended
        ) && matches!(status, models::Status::Idle | models::Status::Busy)
        {
            log::debug!(
                "[session {}] Ignoring status '{}' => '{}'; kernel has already exited",
                self.session_id,
                self.status,
                status
            );
            return;
        }

        self.status = status;

        // When the process is gone ...
        if matches!(status, models::Status::Exited | models::Status::Suspended) {
            // ... answer or clear the execution queue
            if status == models::Status::Suspended {
                let queue = std::mem::replace(&mut self.execution_queue, ExecutionQueue::new());
                for msg in queue.active.iter().chain(queue.pending.iter()) {
                    self.refuse_if_suspended(msg);
                }
            }
            self.execution_queue.clear();
            // ... clear the process ID (no longer running)
            self.process_id = None;
            self.awaiting_input = false;
            // ... and drop RPC listeners, which ends their collectors
            self.rpc_listeners.clear();
            self.control_requests.clear();
            self.suspend_exit_expected = false;
        }

        // When idle, record the time at which the kernel became idle
        if matches!(
            status,
            models::Status::Idle
                | models::Status::Ready
                | models::Status::Exited
                | models::Status::Suspended
        ) {
            self.idle_since = Some(std::time::Instant::now());
            self.nudge_idle().await;
        } else {
            self.idle_since = None;
        }

        // When busy, record the time at which the kernel became busy
        if status == models::Status::Busy {
            self.busy_since = Some(std::time::Instant::now());
        } else {
            self.busy_since = None;
        }

        // Publish the new status to the status stream (for internal use)
        let update = StatusUpdate {
            status: self.status.clone(),
            reason,
        };

        let status_message = WebsocketMessage::Kernel(KernelMessage::Status(update.clone()));
        self.ws_json_tx.send(status_message).await.unwrap();

        // When the kernel becomes idle after executing code, poll the working
        // directory to see if it's changed.
        #[cfg(not(target_os = "windows"))]
        if status == models::Status::Idle {
            if let Some(reason) = update.reason {
                if reason == "execute_request" {
                    self.poll_working_dir().await;
                }
            }
        }
    }
}
