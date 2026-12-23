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

use std::path::PathBuf;
use std::sync::{Arc, OnceLock, RwLock};

use kallichore_api::models;

use store::SuspendStore;

static STORE: RwLock<Option<Arc<SuspendStore>>> = RwLock::new(None);

/// Why the store at `--suspend-dir` could not be opened, if it couldn't.
static OPEN_ERROR: OnceLock<String> = OnceLock::new();

/// Enable suspend with the store at `--suspend-dir`. Without it the feature is off.
pub fn init(store: SuspendStore) {
    *STORE.write().unwrap() = Some(Arc::new(store));
}

/// Leave suspend off because the store at `--suspend-dir` cannot be used;
/// `reason` is reported to clients that ask for it.
pub fn init_failed(reason: String) {
    let _ = OPEN_ERROR.set(reason);
}

pub fn store() -> Option<Arc<SuspendStore>> {
    STORE.read().unwrap().clone()
}

/// Keep suspended sessions in the store at `root` from now on. Sessions in
/// the previous store stay there. Refused while a session is being suspended
/// or resumed, since those operations work in the previous store.
pub fn relocate(root: PathBuf) -> Result<(), SuspendError> {
    let mut slot = STORE.write().unwrap();
    let current = slot.as_ref().ok_or(SuspendError::Disabled)?;
    if current.root() == root {
        return Ok(());
    }
    if current.is_busy() {
        return Err(SuspendError::InvalidState(
            "A session is being suspended or resumed".to_string(),
        ));
    }
    let store = current
        .reopen(root.clone())
        .map_err(|e| SuspendError::Failed(format!("Cannot use {}: {}", root.display(), e)))?;
    log::info!("Suspended sessions are now kept in {}", root.display());
    *slot = Some(Arc::new(store));
    Ok(())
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
            SuspendError::Disabled => match OPEN_ERROR.get() {
                Some(reason) => write!(f, "suspend is not enabled: {}", reason),
                None => write!(f, "suspend is not enabled (no --suspend-dir)"),
            },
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
            details: match self {
                SuspendError::Disabled => OPEN_ERROR.get().cloned(),
                _ => None,
            },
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
