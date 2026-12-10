//
// control.rs
//
// Copyright (C) 2026 Posit Software, PBC. All rights reserved.
// Licensed under the Elastic License 2.0. See LICENSE.txt for license information.
//
//

//! Custom control requests and the messages parented to them.

use std::time::Duration;

use kcshared::jupyter_message::{JupyterChannel, JupyterMessage, JupyterMessageHeader};
use tokio::sync::mpsc;

use super::{make_message_id, KernelSession};

#[derive(Debug)]
pub enum ControlError {
    SendFailed(String),
    Timeout,
    /// The listener was dropped, which happens when the kernel exits.
    ChannelClosed,
}

impl std::fmt::Display for ControlError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ControlError::SendFailed(e) => write!(f, "failed to send control request: {}", e),
            ControlError::Timeout => write!(f, "the kernel did not reply in time"),
            ControlError::ChannelClosed => write!(f, "the kernel exited"),
        }
    }
}

impl KernelSession {
    /// Send `msg_type` on the control channel. Returns the request's ID and a
    /// receiver for every message parented to it (the reply and IOPub
    /// messages, `status` included), which stays registered until
    /// `control_forget` or the kernel exits.
    pub async fn control_send(
        &self,
        msg_type: &str,
        content: serde_json::Value,
    ) -> Result<(String, mpsc::UnboundedReceiver<JupyterMessage>), ControlError> {
        let msg_id = make_message_id();
        let (tx, rx) = mpsc::unbounded_channel::<JupyterMessage>();
        {
            let mut state = self.state.write().await;
            if state.process_id.is_none() {
                return Err(ControlError::ChannelClosed);
            }
            state.rpc_listeners.insert(msg_id.clone(), tx);
        }
        let msg = JupyterMessage {
            header: JupyterMessageHeader {
                msg_id: msg_id.clone(),
                msg_type: msg_type.to_string(),
            },
            parent_header: None,
            channel: JupyterChannel::Control,
            content,
            metadata: serde_json::json!({}),
            buffers: vec![],
        };
        if let Err(e) = self.ws_zmq_tx.send(msg).await {
            self.control_forget(&msg_id).await;
            return Err(ControlError::SendFailed(e.to_string()));
        }
        Ok((msg_id, rx))
    }

    pub async fn control_forget(&self, msg_id: &str) {
        self.state.write().await.rpc_listeners.remove(msg_id);
    }

    /// Send `msg_type` on the control channel and collect the messages
    /// parented to it, except `status`, until one of type `terminal` arrives.
    pub async fn control_collect(
        &self,
        msg_type: &str,
        content: serde_json::Value,
        terminal: &str,
        timeout: Duration,
    ) -> Result<Vec<JupyterMessage>, ControlError> {
        let (msg_id, mut rx) = self.control_send(msg_type, content).await?;
        let result = async {
            let deadline = tokio::time::Instant::now() + timeout;
            let mut collected = Vec::new();
            loop {
                let msg = tokio::time::timeout_at(deadline, rx.recv())
                    .await
                    .map_err(|_| ControlError::Timeout)?
                    .ok_or(ControlError::ChannelClosed)?;
                if msg.header.msg_type == "status" {
                    continue;
                }
                let done = msg.header.msg_type == terminal;
                collected.push(msg);
                if done {
                    return Ok(collected);
                }
            }
        }
        .await;
        self.control_forget(&msg_id).await;
        result
    }

    /// Send a control request and return the content of its reply.
    pub async fn control_request(
        &self,
        msg_type: &str,
        content: serde_json::Value,
        timeout: Duration,
    ) -> Result<serde_json::Value, ControlError> {
        let reply = msg_type.replace("_request", "_reply");
        let mut msgs = self
            .control_collect(msg_type, content, &reply, timeout)
            .await?;
        Ok(msgs.pop().map(|m| m.content).unwrap_or_default())
    }
}
