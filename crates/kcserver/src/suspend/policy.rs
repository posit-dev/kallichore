//
// policy.rs
//
// Copyright (C) 2026 Posit Software, PBC. All rights reserved.
// Licensed under the Elastic License 2.0. See LICENSE.txt for license information.
//
//

//! Suspending several sessions at once (plan decision D11).

use std::time::Duration;

use kallichore_api::models::{self, SessionSuspendResultStatus as Outcome};

use crate::kernel_session::KernelSession;

const POLL: Duration = Duration::from_millis(100);

fn result(session: &KernelSession, status: Outcome) -> models::SessionSuspendResult {
    models::SessionSuspendResult::new(session.connection.session_id.clone(), status)
}

/// Suspend `sessions`. Strict mode refuses (returning `false`) if any
/// session has blockers; best effort suspends what it can and, with
/// `shutdown`, shuts down the rest.
pub async fn suspend_all(
    sessions: Vec<KernelSession>,
    req: &models::SuspendAll,
) -> (bool, models::SuspendAllResult) {
    let mut targets = vec![];
    for session in sessions {
        let status = session.state.read().await.status;
        let wanted = match &req.session_ids {
            Some(ids) => ids.contains(&session.connection.session_id),
            None => !matches!(
                status,
                models::Status::Exited | models::Status::Uninitialized | models::Status::Suspended
            ),
        };
        if wanted {
            targets.push(session);
        }
    }
    let suspend = models::SuspendSession::new(req.reason);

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

    let shutdown = req.mode == models::SuspendAllMode::BestEffort && req.shutdown == Some(true);
    let results = futures::future::join_all(
        targets
            .iter()
            .map(|session| suspend_and_wait(session, &suspend, shutdown)),
    )
    .await;
    (true, models::SuspendAllResult::new(results))
}

async fn suspend_and_wait(
    session: &KernelSession,
    req: &models::SuspendSession,
    shutdown: bool,
) -> models::SessionSuspendResult {
    let blockers = match session.suspend(req).await {
        Ok(check) if check.blockers.is_empty() => None,
        Ok(check) => Some(check.blockers),
        Err(e) => {
            let mut r = result(session, Outcome::Failed);
            r.error = Some(e.to_string());
            return r;
        }
    };
    if let Some(blockers) = blockers {
        let mut r = result(session, Outcome::Blocked);
        if shutdown && session.shutdown().await.is_ok() {
            r.status = Outcome::ShutDown;
        }
        r.blockers = Some(blockers);
        return r;
    }
    loop {
        // The suspend is over once its cancel handle is gone
        let state = session.state.read().await;
        match state.status {
            _ if state.suspend_cancel.is_some() => {}
            models::Status::Suspended => return result(session, Outcome::Suspended),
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
