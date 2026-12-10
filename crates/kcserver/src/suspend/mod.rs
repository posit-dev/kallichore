//
// mod.rs
//
// Copyright (C) 2026 Posit Software, PBC. All rights reserved.
// Licensed under the Elastic License 2.0. See LICENSE.txt for license information.
//
//

//! Suspending sessions to disk and resuming them. See
//! `doc/suspend-protocol.md` and `doc/suspend-store.md`.

pub mod policy;
pub mod restore;
pub mod session;
pub mod store;

use std::sync::{Arc, OnceLock};

use kallichore_api::models;

use store::SuspendStore;

static STORE: OnceLock<Arc<SuspendStore>> = OnceLock::new();

/// Enable suspend with the store at `--suspend-dir`. Without it the feature is off.
pub fn init(store: SuspendStore) {
    let _ = STORE.set(Arc::new(store));
}

pub fn store() -> Option<Arc<SuspendStore>> {
    STORE.get().cloned()
}

/// Errors from suspend operations that are not blockers.
#[derive(Debug)]
pub enum SuspendError {
    /// Suspend is not enabled on this server.
    Disabled,
    /// The session is in a state where the operation makes no sense.
    InvalidState(String),
    /// Anything else.
    Failed(String),
}

impl std::fmt::Display for SuspendError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            SuspendError::Disabled => write!(f, "suspend is not enabled (no --suspend-dir)"),
            SuspendError::InvalidState(m) | SuspendError::Failed(m) => write!(f, "{}", m),
        }
    }
}

impl SuspendError {
    pub fn to_model(&self) -> models::Error {
        let code = match self {
            SuspendError::Disabled => "suspend_disabled",
            SuspendError::InvalidState(_) => "invalid_state",
            SuspendError::Failed(_) => "failed",
        };
        models::Error {
            code: code.to_string(),
            message: self.to_string(),
            details: None,
        }
    }
}

impl From<store::StoreError> for SuspendError {
    fn from(e: store::StoreError) -> Self {
        SuspendError::Failed(e.to_string())
    }
}

pub fn blocker(kind: &str, message: impl Into<String>) -> models::Blocker {
    models::Blocker {
        kind: kind.to_string(),
        message: message.into(),
        objects: None,
    }
}
