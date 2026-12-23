//
// suspend_test.rs
//
// Copyright (C) 2026 Posit Software, PBC. All rights reserved.
// Licensed under the Elastic License 2.0. See LICENSE.txt for license information.
//

//! Suspending and resuming sessions, against `suspend_test_kernel.py`.

#[path = "common/mod.rs"]
mod common;

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use common::test_utils::{
    create_session_with_client, create_test_session, get_python_executable, is_ipykernel_available,
    ClientContext,
};
use common::transport::CommunicationChannel;
use common::TestServer;
use kallichore_api::models::{
    self, ActiveSession, ExecuteRequest, RestoreAction, RestoreActionAction, ResumeSession,
    SessionSuspendResultStatus, Status, SuspendAll, SuspendAllMode, SuspendReason, SuspendSession,
    UnserializableAction, VarAction, VarActionType,
};
use kallichore_api::{
    ApiNoContext, ExecuteCodeResponse, GetServerConfigurationResponse, GetSessionResponse,
    GetSuspendStoreResponse, ListSessionsResponse, ReassignSessionResponse, RestoreSessionResponse, ResumeSessionResponse,
    SetServerConfigurationResponse, ShutdownServerResponse, StartSessionResponse,
    SuspendAllResponse, SuspendSessionResponse, UpdateClientMetadataResponse,
};
use kcshared::jupyter_message::{JupyterChannel, JupyterMessage, JupyterMessageHeader};
use kcshared::websocket_message::WebsocketMessage;
use serde_json::json;
use tempfile::TempDir;
use uuid::Uuid;

type Client = Box<dyn ApiNoContext<ClientContext> + Send + Sync>;

async fn python() -> Option<String> {
    if !is_ipykernel_available().await {
        println!("Skipping: ipykernel not available");
        return None;
    }
    get_python_executable().await
}

async fn server(store: &Path, extra: &[&str]) -> TestServer {
    let mut args = vec!["--suspend-dir", store.to_str().unwrap()];
    args.extend_from_slice(extra);
    TestServer::start_http_with_args(&args).await
}

fn store_dir() -> (TempDir, PathBuf) {
    let tmp = TempDir::new().unwrap();
    let store = tmp.path().join("store");
    (tmp, store)
}

fn test_kernel_session(id: &str, python: &str, env: &[(&str, &str)]) -> models::NewSession {
    let mut session = create_test_session(id.to_string(), python);
    session.argv = vec![
        python.to_string(),
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/suspend_test_kernel.py")
            .to_string_lossy()
            .to_string(),
        "-f".to_string(),
        "{connection_file}".to_string(),
    ];
    session.workspace_key = Some("file:///proj".to_string());
    session.client_metadata = Some(json!({ "sessionName": "test" }));
    session.env = env
        .iter()
        .map(|(name, value)| VarAction {
            action: VarActionType::Replace,
            name: name.to_string(),
            value: value.to_string(),
        })
        .collect();
    session
}

/// Whether a kernel could not start because another process bound one of its
/// ports first. kcserver picks free ports and the kernel binds them later, so
/// with many servers starting kernels at once this happens now and then.
fn port_taken(e: &models::StartupError) -> bool {
    e.output
        .as_deref()
        .is_some_and(|o| o.contains("Address already in use") || o.contains("Address in use"))
}

const START_TRIES: usize = 3;

async fn start(client: &Client, session: models::NewSession) -> String {
    let id = session.session_id.clone();
    create_session_with_client(client, session).await;
    for tries in 1.. {
        match client.start_session(id.clone()).await.unwrap() {
            StartSessionResponse::Started(_) => break,
            StartSessionResponse::StartFailed(e) if port_taken(&e) && tries < START_TRIES => {}
            other => panic!("start failed: {:?}", other),
        }
    }
    wait_for(client, &id, "idle", |s| s.status == Status::Idle).await;
    id
}

async fn start_test_kernel(client: &Client, python: &str, env: &[(&str, &str)]) -> String {
    let id = format!("suspend-{}", Uuid::new_v4());
    start(client, test_kernel_session(&id, python, env)).await
}

async fn session(client: &Client, id: &str) -> ActiveSession {
    match client.get_session(id.to_string()).await.unwrap() {
        GetSessionResponse::SessionDetails(s) => s,
        other => panic!("get_session: {:?}", other),
    }
}

async fn wait_for<F: Fn(&ActiveSession) -> bool>(
    client: &Client,
    id: &str,
    what: &str,
    f: F,
) -> ActiveSession {
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        let s = session(client, id).await;
        if f(&s) {
            return s;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for {}; status {:?}, suspend {:?}, restore {:?}",
            what,
            s.status,
            s.suspend,
            s.restore
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

async fn execute(client: &Client, id: &str, code: &str) -> String {
    match client
        .execute_code(id.to_string(), ExecuteRequest::new(code.to_string()))
        .await
        .unwrap()
    {
        ExecuteCodeResponse::ExecutionCompleted(reply) => {
            assert_eq!(
                reply.status,
                models::ExecuteReplyStatus::Ok,
                "{:?}",
                reply.error_name
            );
            reply.output.iter().filter_map(|o| o.text.clone()).collect()
        }
        other => panic!("execute: {:?}", other),
    }
}

fn suspend_req() -> SuspendSession {
    SuspendSession::new(SuspendReason::User)
}

async fn suspend(client: &Client, id: &str) -> ActiveSession {
    match client
        .suspend_session(id.to_string(), suspend_req())
        .await
        .unwrap()
    {
        SuspendSessionResponse::SuspendStarted(_) => {}
        other => panic!("suspend: {:?}", other),
    }
    wait_for(client, id, "suspended", |s| {
        s.status == Status::Suspended
            && s.suspend.as_ref().is_some_and(|i| i.suspended_at.is_some())
    })
    .await
}

async fn resume(client: &Client, id: &str, req: Option<ResumeSession>) -> models::ResumeResult {
    for tries in 1.. {
        match client
            .resume_session(id.to_string(), req.clone())
            .await
            .unwrap()
        {
            ResumeSessionResponse::Resumed(r) => return r,
            ResumeSessionResponse::ResumeFailed(e) if port_taken(&e) && tries < START_TRIES => {}
            other => panic!("resume: {:?}", other),
        }
    }
    unreachable!()
}

fn session_dir(store: &Path, id: &str) -> PathBuf {
    store.join("sessions").join(id)
}

#[tokio::test]
async fn test_suspend_resume_round_trip() {
    let Some(python) = python().await else { return };
    let (_tmp, store) = store_dir();
    let server = server(&store, &[]).await;
    let client = server.create_client().await;
    let id = start_test_kernel(&client, &python, &[]).await;
    assert_eq!(session(&client, &id).await.can_suspend, Some(true));

    execute(&client, &id, "x = 41\ny = [1, 2]\nz = y\nf = lambda: 1").await;
    let s = suspend(&client, &id).await;

    // The record, the kernel's data, and what clients see
    let record: serde_json::Value = serde_json::from_slice(
        &std::fs::read(session_dir(&store, &id).join("session.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(record["state"], "suspended");
    assert_eq!(record["workspace_id"], "file:///proj");
    assert_eq!(record["client_metadata"]["sessionName"], "test");
    assert!(!session_dir(&store, &id).join("lock").exists());
    let info = s.suspend.unwrap();
    assert_eq!(info.reason, SuspendReason::User);
    assert_eq!(info.object_count, Some(3));
    assert_eq!(info.skipped.unwrap()[0].name, "f");
    assert!(info.disk_bytes.unwrap() > 0);
    assert_eq!(s.process_id, None);
    let variables = match client.get_suspended_variables(id.clone()).await.unwrap() {
        kallichore_api::GetSuspendedVariablesResponse::SavedVariables(v) => v,
        other => panic!("{:?}", other),
    };
    assert_eq!(variables["variables"].as_array().unwrap().len(), 3);

    // Anything that needs a process is refused
    match client.start_session(id.clone()).await.unwrap() {
        StartSessionResponse::StartFailed(_) => {}
        other => panic!("start of a suspended session: {:?}", other),
    }

    let result = resume(&client, &id, None).await;
    assert_eq!(result.restore.total_objects, 3);
    let s = session(&client, &id).await;
    assert_eq!(s.status, Status::Idle);
    assert!(s.restore.is_some());

    // A cell loads what it mentions; the rest loads in the background
    assert_eq!(execute(&client, &id, "print(x + 1)").await.trim(), "42");
    match client
        .restore_session(id.clone(), RestoreAction::new(RestoreActionAction::Load))
        .await
        .unwrap()
    {
        RestoreSessionResponse::Done(_) => {}
        other => panic!("load: {:?}", other),
    }
    wait_for(&client, &id, "restore complete", |s| s.restore.is_none()).await;
    assert!(!session_dir(&store, &id).exists(), "snapshot not deleted");
    assert_eq!(execute(&client, &id, "print(y == z)").await.trim(), "True");
}

#[tokio::test]
async fn test_resume_in_another_server() {
    let Some(python) = python().await else { return };
    let (_tmp, store) = store_dir();
    let id = {
        let server = server(&store, &[]).await;
        let client = server.create_client().await;
        let id = start_test_kernel(&client, &python, &[]).await;
        execute(&client, &id, "x = 'kept'").await;
        suspend(&client, &id).await;
        id
    };

    // A new server finds the session in the store
    let server = server(&store, &[]).await;
    let client = server.create_client().await;
    let listed = match client.list_sessions().await.unwrap() {
        ListSessionsResponse::ListOfActiveSessions(list) => list.sessions,
    };
    let s = listed.iter().find(|s| s.session_id == id).expect("listed");
    assert_eq!(s.status, Status::Suspended);
    assert_eq!(s.workspace_key.as_deref(), Some("file:///proj"));

    let mut req = ResumeSession::new();
    req.background = Some(true);
    resume(&client, &id, Some(req)).await;
    wait_for(&client, &id, "restore complete", |s| s.restore.is_none()).await;
    assert_eq!(execute(&client, &id, "print(x)").await.trim(), "kept");
}

#[tokio::test]
async fn test_relocate_store() {
    let Some(python) = python().await else { return };
    let (tmp, store) = store_dir();
    let server = server(&store, &[]).await;
    let client = server.create_client().await;
    let moved = start_test_kernel(&client, &python, &[]).await;
    let left = start_test_kernel(&client, &python, &[]).await;
    execute(&client, &moved, "x = 'moved'").await;
    suspend(&client, &moved).await;
    suspend(&client, &left).await;

    // Move one session to a new store, as a client does, then switch to it
    let new_store = tmp.path().join("new");
    std::fs::create_dir_all(new_store.join("sessions")).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&new_store, std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    std::fs::rename(session_dir(&store, &moved), session_dir(&new_store, &moved)).unwrap();
    let mut config = models::ServerConfiguration::new();
    config.suspend_dir = Some(new_store.to_str().unwrap().to_string());
    match client.set_server_configuration(config).await.unwrap() {
        SetServerConfigurationResponse::ConfigurationUpdated(_) => {}
        other => panic!("{:?}", other),
    }
    match client.get_server_configuration().await.unwrap() {
        GetServerConfigurationResponse::TheCurrentServerConfiguration(c) => {
            assert_eq!(c.suspend_dir.as_deref(), new_store.to_str())
        }
        other => panic!("{:?}", other),
    }

    // The session left behind is forgotten; the moved one resumes
    let ListSessionsResponse::ListOfActiveSessions(listed) = client.list_sessions().await.unwrap();
    let ids: Vec<_> = listed
        .sessions
        .iter()
        .map(|s| s.session_id.clone())
        .collect();
    assert_eq!(ids, vec![moved.clone()]);
    resume(&client, &moved, None).await;
    assert_eq!(execute(&client, &moved, "print(x)").await.trim(), "moved");
    assert!(session_dir(&store, &left).exists());
}

#[tokio::test]
async fn test_cancel_suspend() {
    let Some(python) = python().await else { return };
    let (_tmp, store) = store_dir();
    let server = server(&store, &[]).await;
    let client = server.create_client().await;
    let id = start_test_kernel(&client, &python, &[("SUSPEND_TEST_SAVE_DELAY", "1")]).await;
    execute(&client, &id, "a = 1\nb = 2\nc = 3\nd = 4").await;

    match client
        .suspend_session(id.clone(), suspend_req())
        .await
        .unwrap()
    {
        SuspendSessionResponse::SuspendStarted(_) => {}
        other => panic!("suspend: {:?}", other),
    }
    wait_for(&client, &id, "progress", |s| {
        s.suspend.as_ref().is_some_and(|i| i.progress.is_some())
    })
    .await;
    assert!(session_dir(&store, &id).exists());
    match client.cancel_suspend(id.clone()).await.unwrap() {
        kallichore_api::CancelSuspendResponse::CancelRequested(_) => {}
        other => panic!("cancel: {:?}", other),
    }

    wait_for(&client, &id, "idle", |s| s.status == Status::Idle).await;
    assert!(
        !session_dir(&store, &id).exists(),
        "partial data left behind"
    );
    assert_eq!(execute(&client, &id, "print(a + d)").await.trim(), "5");
}

#[tokio::test]
async fn test_kernel_death_mid_suspend() {
    let Some(python) = python().await else { return };
    let (_tmp, store) = store_dir();
    let server = server(&store, &[]).await;
    let client = server.create_client().await;
    let id = start_test_kernel(&client, &python, &[("SUSPEND_TEST_DIE_ON_SAVE", "1")]).await;
    execute(&client, &id, "a = 1").await;
    match client
        .suspend_session(id.clone(), suspend_req())
        .await
        .unwrap()
    {
        SuspendSessionResponse::SuspendStarted(_) => {}
        other => panic!("suspend: {:?}", other),
    }
    wait_for(&client, &id, "exited", |s| s.status == Status::Exited).await;
    // Give the suspend task a moment to clean up after the exit
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(!session_dir(&store, &id).exists());
}

#[tokio::test]
async fn test_kernel_death_mid_restore() {
    let Some(python) = python().await else { return };
    let (_tmp, store) = store_dir();
    let server = server(&store, &[]).await;
    let client = server.create_client().await;
    let session = test_kernel_session(
        &format!("suspend-{}", Uuid::new_v4()),
        &python,
        &[("SUSPEND_TEST_DIE_ON_LOAD", "big")],
    );
    let mut fresh = session.clone();
    fresh.env = vec![];
    let id = start(&client, session).await;
    execute(&client, &id, "small = 1\nbig = 'x' * 1000").await;
    suspend(&client, &id).await;

    resume(&client, &id, None).await;
    assert_eq!(execute(&client, &id, "print(small)").await.trim(), "1");
    let _ = client
        .execute_code(
            id.clone(),
            ExecuteRequest::new("print(len(big))".to_string()),
        )
        .await;
    let s = wait_for(&client, &id, "suspended again", |s| {
        s.status == Status::Suspended && s.restore.is_none()
    })
    .await;
    let info = s.suspend.unwrap();
    assert_eq!(info.resume_attempts, Some(1));
    assert!(
        info.last_error.as_deref().unwrap_or("").contains("big"),
        "{:?}",
        info.last_error
    );
    assert!(session_dir(&store, &id).exists(), "snapshot must survive");

    // Resuming with a launch spec that works restores everything
    let mut req = ResumeSession::new();
    req.launch = Some(fresh);
    req.background = Some(true);
    resume(&client, &id, Some(req)).await;
    wait_for(&client, &id, "restore complete", |s| s.restore.is_none()).await;
    assert_eq!(
        execute(&client, &id, "print(len(big))").await.trim(),
        "1000"
    );
}

#[tokio::test]
async fn test_stale_records_recovered_at_startup() {
    let (_tmp, store) = store_dir();
    let dead_pid = 999_999;
    let host = {
        let output = std::process::Command::new("hostname").output().unwrap();
        String::from_utf8_lossy(&output.stdout).trim().to_string()
    };
    let write = |id: &str, state: &str| {
        let dir = session_dir(&store, id);
        std::fs::create_dir_all(dir.join("kernel-1")).unwrap();
        let mut record = json!({
            "version": 1, "session_id": id, "state": state, "reason": "user",
            "workspace_id": null, "instance_id": null, "client_metadata": null,
            "launch": serde_json::to_value(create_test_session(id.to_string(), "python3")).unwrap(),
            "language": "python", "display_name": "Test", "session_mode": "console",
            "notebook_uri": null, "input_prompt": ">", "continuation_prompt": "+",
            "kernel_info": {}, "created": "2026-12-01T00:00:00Z", "last_used": "2026-12-01T00:00:00Z",
            "suspended_at": "2026-12-01T00:00:00Z", "kernel_dir": "kernel-1", "disk_bytes": 10,
            "memory_bytes_at_suspend": null, "object_count": 1, "skipped": [],
            "resume_attempts": 0, "last_error": null, "restore": null,
            "future_field": "kept",
        });
        record["state"] = json!(state);
        std::fs::write(dir.join("session.json"), record.to_string()).unwrap();
        let lock = json!({
            "server_id": "gone", "pid": dead_pid, "host": host,
            "acquired": "2026-12-01T00:00:00Z", "heartbeat": chrono::Utc::now(),
        });
        std::fs::write(dir.join("lock"), lock.to_string()).unwrap();
    };
    write("was-resuming", "resuming");
    write("was-suspending", "suspending");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&store, std::fs::Permissions::from_mode(0o700)).unwrap();
    }

    let server = server(&store, &[]).await;
    let client = server.create_client().await;
    let s = session(&client, "was-resuming").await;
    assert_eq!(s.status, Status::Suspended);
    assert_eq!(
        s.suspend.unwrap().last_error.as_deref(),
        Some("Interrupted while resuming")
    );
    let record: serde_json::Value = serde_json::from_slice(
        &std::fs::read(session_dir(&store, "was-resuming").join("session.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(record["future_field"], "kept");
    assert!(!session_dir(&store, "was-resuming").join("lock").exists());
    assert!(!session_dir(&store, "was-suspending").exists());

    // Deleting a suspended session deletes its snapshot
    match client
        .delete_session("was-resuming".to_string())
        .await
        .unwrap()
    {
        kallichore_api::DeleteSessionResponse::SessionDeleted(_) => {}
        other => panic!("delete: {:?}", other),
    }
    assert!(!session_dir(&store, "was-resuming").exists());
}

#[tokio::test]
async fn test_blockers() {
    let Some(python) = python().await else { return };
    let (_tmp, store) = store_dir();
    let server = server(&store, &["--suspend-max-size", "100"]).await;
    let client = server.create_client().await;
    let id = start_test_kernel(&client, &python, &[("SUSPEND_TEST_ESTIMATE", "1000")]).await;
    execute(&client, &id, "f = lambda: 1").await;

    let mut req = suspend_req();
    req.dry_run = Some(true);
    req.unserializable = Some(UnserializableAction::Block);
    let check = match client
        .suspend_session(id.clone(), req.clone())
        .await
        .unwrap()
    {
        SuspendSessionResponse::DryRunResult(check) => check,
        other => panic!("{:?}", other),
    };
    let kinds: Vec<&str> = check.blockers.iter().map(|b| b.kind.as_str()).collect();
    assert!(kinds.contains(&"cache_full"), "{:?}", kinds);
    assert!(kinds.contains(&"unserializable"), "{:?}", kinds);

    req.dry_run = None;
    match client.suspend_session(id.clone(), req).await.unwrap() {
        SuspendSessionResponse::TheSessionCannotBeSuspended(check) => {
            assert!(!check.blockers.is_empty())
        }
        other => panic!("{:?}", other),
    }
    assert_eq!(session(&client, &id).await.status, Status::Idle);
}

#[tokio::test]
async fn test_suspend_disabled_without_store() {
    let Some(python) = python().await else { return };
    let server = TestServer::start().await;
    let client = server.create_client().await;
    let id = start_test_kernel(&client, &python, &[]).await;
    assert_eq!(session(&client, &id).await.can_suspend, Some(false));
    match client.suspend_session(id, suspend_req()).await.unwrap() {
        SuspendSessionResponse::InvalidRequest(e) => assert_eq!(e.code, "suspend_disabled"),
        other => panic!("{:?}", other),
    }
    let req = models::ShutdownServer {
        suspend: Some(true),
    };
    match client.shutdown_server(Some(req)).await.unwrap() {
        ShutdownServerResponse::ShutdownFailed(e) => assert_eq!(e.code, "suspend_disabled"),
        other => panic!("{:?}", other),
    }
}

#[cfg(unix)]
#[tokio::test]
async fn test_suspend_disabled_gives_reason_store_is_unusable() {
    use std::os::unix::fs::PermissionsExt;
    let (_tmp, store) = store_dir();
    std::fs::create_dir(&store).unwrap();
    std::fs::set_permissions(&store, std::fs::Permissions::from_mode(0o755)).unwrap();
    let server = server(&store, &[]).await;
    let client = server.create_client().await;
    match client.get_suspend_store().await.unwrap() {
        GetSuspendStoreResponse::SuspendIsNotEnabled(e) => {
            assert_eq!(e.code, "suspend_disabled");
            let details = e.details.unwrap();
            assert!(
                details.contains("accessible to other users (mode 755)"),
                "{}",
                details
            );
        }
        other => panic!("{:?}", other),
    }
}

#[tokio::test]
async fn test_suspend_all_strict_and_best_effort() {
    let Some(python) = python().await else { return };
    let (_tmp, store) = store_dir();
    let mut server = server(&store, &[]).await;
    let client = server.create_client().await;
    let able = start_test_kernel(&client, &python, &[]).await;
    let plain = start(
        &client,
        create_test_session(format!("plain-{}", Uuid::new_v4()), &python),
    )
    .await;

    let mut req = SuspendAll::new(SuspendAllMode::Strict, SuspendReason::Shutdown);
    match client.suspend_all(req.clone()).await.unwrap() {
        SuspendAllResponse::Refused(result) => {
            assert_eq!(result.results.len(), 1);
            assert_eq!(result.results[0].session_id, plain);
            assert_eq!(
                result.results[0].status,
                SessionSuspendResultStatus::Blocked
            );
        }
        other => panic!("strict: {:?}", other),
    }
    assert_eq!(session(&client, &able).await.status, Status::Idle);

    // Strict with shutdown: refused, and the server stays up
    req.shutdown = Some(true);
    match client.suspend_all(req.clone()).await.unwrap() {
        SuspendAllResponse::Refused(result) => assert_eq!(result.exiting, Some(false)),
        other => panic!("strict: {:?}", other),
    }
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert!(server.is_running());

    // Best effort with shutdown: suspend what can be, stop the rest, exit
    let plain_pid = session(&client, &plain).await.process_id.unwrap();
    req.mode = SuspendAllMode::BestEffort;
    match client.suspend_all(req).await.unwrap() {
        SuspendAllResponse::Results(result) => {
            assert_eq!(result.exiting, Some(true));
            for r in result.results {
                let expected = if r.session_id == able {
                    SessionSuspendResultStatus::Suspended
                } else {
                    SessionSuspendResultStatus::ShutDown
                };
                assert_eq!(r.status, expected, "{:?}", r);
            }
        }
        other => panic!("best effort: {:?}", other),
    }
    wait_exit(&mut server).await;
    assert!(!alive(plain_pid));
    assert_eq!(record(&store, &able)["state"], "suspended");

    // Strict with shutdown and nothing blocking: exit
    let mut server = self::server(&store, &[]).await;
    let client = server.create_client().await;
    let id = start_test_kernel(&client, &python, &[]).await;
    let mut req = SuspendAll::new(SuspendAllMode::Strict, SuspendReason::Host);
    req.shutdown = Some(true);
    match client.suspend_all(req).await.unwrap() {
        SuspendAllResponse::Results(result) => {
            assert_eq!(result.exiting, Some(true));
            assert_eq!(
                result.results[0].status,
                SessionSuspendResultStatus::Suspended
            );
        }
        other => panic!("strict: {:?}", other),
    }
    wait_exit(&mut server).await;
    assert_eq!(record(&store, &id)["reason"], "host");
}

/// Wait for the server process to exit by itself.
async fn wait_exit(server: &mut TestServer) {
    let deadline = Instant::now() + Duration::from_secs(60);
    while server.is_running() {
        assert!(Instant::now() < deadline, "server did not exit");
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

#[cfg(unix)]
fn alive(pid: i32) -> bool {
    // SAFETY: kill(2) with signal 0 only checks the pid.
    #[allow(unsafe_code)]
    unsafe {
        libc::kill(pid, 0) == 0
    }
}

#[cfg(windows)]
fn alive(pid: i32) -> bool {
    let output = std::process::Command::new("tasklist")
        .args(["/NH", "/FI", &format!("PID eq {}", pid)])
        .output()
        .unwrap();
    String::from_utf8_lossy(&output.stdout).contains(&format!(" {} ", pid))
}

fn record(store: &Path, id: &str) -> serde_json::Value {
    let text = std::fs::read_to_string(session_dir(store, id).join("session.json")).unwrap();
    serde_json::from_str(&text).unwrap()
}

/// A server with suspend on shutdown and one suspendable session with data.
async fn shutdown_fixture(
    python: &str,
    store: &Path,
    env: &[(&str, &str)],
) -> (TestServer, Client, String, i32) {
    let server = server(store, &["--shutdown-action", "suspend"]).await;
    let client = server.create_client().await;
    let id = start_test_kernel(&client, python, env).await;
    execute(&client, &id, "a = 1\nb = 2").await;
    let pid = session(&client, &id).await.process_id.unwrap();
    (server, client, id, pid)
}

async fn set_grace(client: &Client, seconds: i32) {
    let mut config = models::ServerConfiguration::new();
    config.no_client_grace_seconds = Some(seconds);
    match client.set_server_configuration(config).await.unwrap() {
        SetServerConfigurationResponse::ConfigurationUpdated(_) => {}
        other => panic!("configure: {:?}", other),
    }
}

#[cfg(unix)]
#[tokio::test]
async fn test_shutdown_during_strict_suspend_all() {
    let Some(python) = python().await else { return };
    let (_tmp, store) = store_dir();
    let mut server = server(&store, &[]).await;
    let client = server.create_client().await;
    let slow = start_test_kernel(&client, &python, &[("SUSPEND_TEST_SAVE_DELAY", "2")]).await;
    execute(&client, &slow, "a = 1\nb = 2").await;
    let flaky = start_test_kernel(&client, &python, &[("SUSPEND_TEST_FAIL_ONCE", "1")]).await;
    execute(&client, &flaky, "c = 3").await;

    let other = server.create_client().await;
    let call = tokio::spawn(async move {
        let req = SuspendAll::new(SuspendAllMode::Strict, SuspendReason::Host);
        other.suspend_all(req).await.unwrap()
    });
    wait_for(&client, &slow, "suspending", |s| {
        s.status == Status::Suspending
    })
    .await;
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert_eq!(session(&client, &flaky).await.status, Status::Idle);

    // The shutdown joins; the failed session gets a best-effort pass
    // SAFETY: plain kill(2) on a pid we own.
    #[allow(unsafe_code)]
    unsafe {
        libc::kill(server.pid() as i32, libc::SIGTERM);
    }
    match call.await.unwrap() {
        SuspendAllResponse::Results(result) => {
            assert_eq!(result.exiting, Some(true));
            for r in result.results {
                assert_eq!(r.status, SessionSuspendResultStatus::Suspended, "{:?}", r);
            }
        }
        other => panic!("{:?}", other),
    }
    wait_exit(&mut server).await;
    for id in [&slow, &flaky] {
        let r = record(&store, id);
        assert_eq!(
            (r["state"].as_str(), r["reason"].as_str()),
            (Some("suspended"), Some("host"))
        );
    }
}

#[tokio::test]
async fn test_shutdown_request_suspends() {
    let Some(python) = python().await else { return };
    let (_tmp, store) = store_dir();
    let server = server(&store, &[]).await;
    let client = server.create_client().await;
    let config = match client.get_server_configuration().await.unwrap() {
        GetServerConfigurationResponse::TheCurrentServerConfiguration(c) => c,
        other => panic!("{:?}", other),
    };
    assert_eq!(config.shutdown_action, Some(models::ShutdownAction::Exit));
    assert_eq!(
        config.suspend_unserializable,
        Some(UnserializableAction::Skip)
    );
    assert_eq!(config.no_client_grace_seconds, Some(30));
    let mut server = server;
    let id = start_test_kernel(&client, &python, &[]).await;
    execute(&client, &id, "a = 41").await;
    let plain = start(
        &client,
        create_test_session(format!("plain-{}", Uuid::new_v4()), &python),
    )
    .await;
    let plain_pid = session(&client, &plain).await.process_id.unwrap();

    // The shutdown action is `exit`; the request overrides it
    let req = models::ShutdownServer {
        suspend: Some(true),
    };
    match client.shutdown_server(Some(req)).await.unwrap() {
        ShutdownServerResponse::ShuttingDown(_) => {}
        other => panic!("{:?}", other),
    }
    wait_exit(&mut server).await;
    assert!(!alive(plain_pid));
    let r = record(&store, &id);
    assert_eq!(
        (r["state"].as_str(), r["reason"].as_str()),
        (Some("suspended"), Some("shutdown"))
    );

    let server = self::server(&store, &[]).await;
    let client = server.create_client().await;
    resume(&client, &id, None).await;
    assert_eq!(execute(&client, &id, "print(a + 1)").await.trim(), "42");
}

/// Run `code`, which takes a while, and wait until the session is busy.
async fn execute_in_background(server: &TestServer, client: &Client, id: &str, code: &str) {
    let other = server.create_client().await;
    let (session_id, req) = (id.to_string(), ExecuteRequest::new(code.to_string()));
    tokio::spawn(async move {
        let _ = other.execute_code(session_id, req).await;
    });
    wait_for(client, id, "busy", |s| s.status == Status::Busy).await;
}

fn release_file(store: &Path) -> PathBuf {
    store.with_file_name("release")
}

/// Code that runs until `release` is called.
fn until_released(store: &Path) -> String {
    format!(
        "import os, time\nwhile not os.path.exists({:?}): time.sleep(0.1)\n",
        release_file(store)
    )
}

fn release(store: &Path) {
    std::fs::write(release_file(store), "").unwrap();
}

async fn shut_down(client: &Client) {
    match client.shutdown_server(None).await.unwrap() {
        ShutdownServerResponse::ShuttingDown(_) => {}
        other => panic!("{:?}", other),
    }
}

#[tokio::test]
async fn test_shutdown_waits_for_busy_sessions() {
    let Some(python) = python().await else { return };
    let (_tmp, store) = store_dir();
    let (mut server, client, busy, _) = shutdown_fixture(&python, &store, &[]).await;
    let idle = start_test_kernel(&client, &python, &[]).await;
    let code = until_released(&store) + "a = 41";
    execute_in_background(&server, &client, &busy, &code).await;

    // The idle session does not wait for the busy one
    shut_down(&client).await;
    wait_for(&client, &idle, "suspended", |s| {
        s.status == Status::Suspended
    })
    .await;
    assert_eq!(session(&client, &busy).await.status, Status::Busy);

    release(&store);
    wait_exit(&mut server).await;
    let server = self::server(&store, &[]).await;
    let client = server.create_client().await;
    resume(&client, &busy, None).await;
    assert_eq!(execute(&client, &busy, "print(a + b)").await.trim(), "43");
}

#[tokio::test]
async fn test_attach_cancels_shutdown_waiting_for_busy_session() {
    let Some(python) = python().await else { return };
    let (_tmp, store) = store_dir();
    let (mut server, client, id, _) = shutdown_fixture(&python, &store, &[]).await;
    let code = until_released(&store) + "a = 41";
    execute_in_background(&server, &client, &id, &code).await;
    shut_down(&client).await;
    tokio::time::sleep(Duration::from_secs(1)).await;

    let url = format!("ws://127.0.0.1:{}/sessions/{}/channels", server.port(), id);
    let _ws = CommunicationChannel::create_websocket(&url).await.unwrap();
    release(&store);
    wait_for(&client, &id, "idle", |s| s.status == Status::Idle).await;
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert!(server.is_running());
    assert_eq!(execute(&client, &id, "print(a + b)").await.trim(), "43");
}

/// A server whose shutdown has suspended one session (whose ID is returned) and
/// waits for another, which is busy until `assert_shutdown_cancelled`.
async fn waiting_shutdown(python: &str, store: &Path) -> (TestServer, Client, String, String) {
    let (server, client, id, _) = shutdown_fixture(python, store, &[]).await;
    // Or the server would exit for lack of clients
    set_grace(&client, 0).await;
    let busy = start_test_kernel(&client, python, &[]).await;
    execute_in_background(&server, &client, &busy, &until_released(store)).await;
    shut_down(&client).await;
    wait_for(&client, &id, "suspended", |s| s.status == Status::Suspended).await;
    (server, client, id, busy)
}

async fn assert_shutdown_cancelled(
    server: &mut TestServer,
    client: &Client,
    store: &Path,
    busy: &str,
) {
    release(store);
    wait_for(client, busy, "idle", |s| s.status == Status::Idle).await;
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert!(server.is_running());
}

#[tokio::test]
async fn test_resume_cancels_waiting_shutdown() {
    let Some(python) = python().await else { return };
    let (_tmp, store) = store_dir();
    let (mut server, client, id, busy) = waiting_shutdown(&python, &store).await;
    resume(&client, &id, None).await;
    assert_shutdown_cancelled(&mut server, &client, &store, &busy).await;
    assert_eq!(execute(&client, &id, "print(a + b)").await.trim(), "3");
}

#[tokio::test]
async fn test_start_cancels_waiting_shutdown() {
    let Some(python) = python().await else { return };
    let (_tmp, store) = store_dir();
    let (mut server, client, _, busy) = waiting_shutdown(&python, &store).await;
    let id = start_test_kernel(&client, &python, &[]).await;
    assert_shutdown_cancelled(&mut server, &client, &store, &busy).await;
    assert_eq!(execute(&client, &id, "print(1)").await.trim(), "1");
}

#[tokio::test]
async fn test_restart_cancels_waiting_shutdown() {
    let Some(python) = python().await else { return };
    let (_tmp, store) = store_dir();
    let (mut server, client, id, busy) = waiting_shutdown(&python, &store).await;
    restart(&client, &id).await;
    assert_shutdown_cancelled(&mut server, &client, &store, &busy).await;
    assert_eq!(execute(&client, &id, "print(1)").await.trim(), "1");
}

#[tokio::test]
async fn test_adopt_cancels_waiting_shutdown() {
    let Some(python) = python().await else { return };
    let (_tmp, store) = store_dir();
    let (_tmp2, store2) = store_dir();
    let owner = server(&store2, &[]).await;
    let owner_client = owner.create_client().await;
    let kernel = start_test_kernel(&owner_client, &python, &[]).await;
    let info = match owner_client.connection_info(kernel).await.unwrap() {
        kallichore_api::ConnectionInfoResponse::ConnectionInfo(info) => info,
        other => panic!("connection info: {:?}", other),
    };

    let (mut server, client, _, busy) = waiting_shutdown(&python, &store).await;
    let id = format!("adopted-{}", Uuid::new_v4());
    create_session_with_client(&client, test_kernel_session(&id, &python, &[])).await;
    match client.adopt_session(id, info).await.unwrap() {
        kallichore_api::AdoptSessionResponse::Adopted(_) => {}
        other => panic!("adopt: {:?}", other),
    }
    assert_shutdown_cancelled(&mut server, &client, &store, &busy).await;
}

#[tokio::test]
async fn test_attach_before_start_cancels_waiting_shutdown() {
    let Some(python) = python().await else { return };
    let (_tmp, store) = store_dir();
    let (mut server, client, _, busy) = waiting_shutdown(&python, &store).await;
    let id = format!("new-{}", Uuid::new_v4());
    create_session_with_client(&client, test_kernel_session(&id, &python, &[])).await;
    let _ws = attach(&server, &id).await;
    assert_shutdown_cancelled(&mut server, &client, &store, &busy).await;
}

/// A restart does not cancel a shutdown requested after it.
#[tokio::test]
async fn test_earlier_restart_does_not_cancel_shutdown() {
    let Some(python) = python().await else { return };
    let (_tmp, store) = store_dir();
    let (mut server, client, id, pid) = shutdown_fixture(&python, &store, &[]).await;
    // Or the server would exit for lack of clients
    set_grace(&client, 0).await;
    execute(
        &client,
        &id,
        "import atexit, time; _ = atexit.register(time.sleep, 3)",
    )
    .await;
    let busy = start_test_kernel(&client, &python, &[]).await;
    execute_in_background(&server, &client, &busy, "import time; time.sleep(10)").await;
    let (other, session_id) = (server.create_client().await, id.clone());
    tokio::spawn(async move {
        let _ = other.restart_session(session_id, None).await;
    });
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert_eq!(session(&client, &id).await.process_id, Some(pid));
    shut_down(&client).await;
    wait_for(&client, &id, "restarted", |s| {
        s.process_id.is_some_and(|p| p != pid)
    })
    .await;
    wait_exit(&mut server).await;
    assert_eq!(record(&store, &busy)["state"], "suspended");
}

/// Code that starts during a suspend check, leaving it unanswered, is waited for.
#[tokio::test]
async fn test_shutdown_waits_for_code_started_during_check() {
    let Some(python) = python().await else { return };
    let (_tmp, store) = store_dir();
    let env = [("SUSPEND_TEST_IGNORE_CHECK_ONCE", "1")];
    let (mut server, client, id, _) = shutdown_fixture(&python, &store, &env).await;
    shut_down(&client).await;
    tokio::time::sleep(Duration::from_secs(1)).await;
    let code = "import time; time.sleep(13); a = 41";
    execute_in_background(&server, &client, &id, code).await;

    wait_exit(&mut server).await;
    let server = self::server(&store, &[]).await;
    let client = server.create_client().await;
    resume(&client, &id, None).await;
    assert_eq!(execute(&client, &id, "print(a + b)").await.trim(), "43");
}

/// Code that starts while a shutdown waits for another session is waited for
/// too, in a session set aside for its child processes.
#[tokio::test]
async fn test_shutdown_waits_for_code_started_meanwhile() {
    let Some(python) = python().await else { return };
    let (_tmp, store) = store_dir();
    let (mut server, client, id, _) = shutdown_fixture(&python, &store, &[]).await;
    execute(&client, &id, SPAWN).await;
    let busy = start_test_kernel(&client, &python, &[]).await;
    execute_in_background(&server, &client, &busy, &until_released(&store)).await;
    shut_down(&client).await;
    tokio::time::sleep(Duration::from_secs(1)).await;
    let code = "import time; time.sleep(6); a = 41";
    execute_in_background(&server, &client, &id, code).await;
    release(&store);

    wait_exit(&mut server).await;
    let server = self::server(&store, &[]).await;
    let client = server.create_client().await;
    resume(&client, &id, None).await;
    assert_eq!(execute(&client, &id, "print(a + b)").await.trim(), "43");
}

/// A shutdown waits for a session that a client starts suspending meanwhile.
#[tokio::test]
async fn test_shutdown_waits_for_suspend_by_client() {
    let Some(python) = python().await else { return };
    let (_tmp, store) = store_dir();
    let (mut server, client, id, _) =
        shutdown_fixture(&python, &store, &[("SUSPEND_TEST_SAVE_DELAY", "2")]).await;
    let mut req = suspend_req();
    req.reason = SuspendReason::User;
    match client.suspend_session(id.clone(), req).await.unwrap() {
        SuspendSessionResponse::SuspendStarted(_) => {}
        other => panic!("{:?}", other),
    }
    shut_down(&client).await;
    wait_exit(&mut server).await;
    let r = record(&store, &id);
    assert_eq!(
        (r["state"].as_str(), r["reason"].as_str()),
        (Some("suspended"), Some("user"))
    );
}

/// A shutdown that joins a suspend-all waits for the busy sessions it skipped.
#[tokio::test]
async fn test_shutdown_joining_suspend_all_waits_for_busy_sessions() {
    shutdown_joining_suspend_all(SuspendReason::Host).await;
}

#[tokio::test]
async fn test_shutdown_joining_user_suspend_all_waits_for_busy_sessions() {
    shutdown_joining_suspend_all(SuspendReason::User).await;
}

async fn shutdown_joining_suspend_all(reason: SuspendReason) {
    let Some(python) = python().await else { return };
    let (_tmp, store) = store_dir();
    let (mut server, client, slow, _) =
        shutdown_fixture(&python, &store, &[("SUSPEND_TEST_SAVE_DELAY", "1")]).await;
    let busy = start_test_kernel(&client, &python, &[]).await;
    execute_in_background(&server, &client, &busy, "import time; time.sleep(6)").await;
    let other = server.create_client().await;
    tokio::spawn(async move {
        let req = SuspendAll::new(SuspendAllMode::BestEffort, reason);
        let _ = other.suspend_all(req).await;
    });
    wait_for(&client, &slow, "suspending", |s| {
        s.status == Status::Suspending
    })
    .await;
    shut_down(&client).await;
    wait_exit(&mut server).await;
    assert_eq!(record(&store, &slow)["state"], "suspended");
    assert_eq!(record(&store, &busy)["state"], "suspended");
}

/// A shutdown requested after a client cancelled another, whose operation is
/// still saving a session, exits once that ends unless a client cancels it too.
#[tokio::test]
async fn test_shutdown_after_cancelled_shutdown() {
    shutdown_after_cancelled_shutdown(false).await;
}

#[tokio::test]
async fn test_shutdown_after_cancelled_shutdown_is_cancelled() {
    shutdown_after_cancelled_shutdown(true).await;
}

async fn shutdown_after_cancelled_shutdown(cancel_again: bool) {
    let Some(python) = python().await else { return };
    let (_tmp, store) = store_dir();
    let (mut server, client, slow, _) =
        shutdown_fixture(&python, &store, &[("SUSPEND_TEST_SAVE_DELAY", "3")]).await;
    let first = start_test_kernel(&client, &python, &[]).await;
    let second = start_test_kernel(&client, &python, &[]).await;
    let (other, id) = (server.create_client().await, slow.clone());
    tokio::spawn(async move {
        let mut req = SuspendAll::new(SuspendAllMode::BestEffort, SuspendReason::User);
        req.session_ids = Some(vec![id]);
        let _ = other.suspend_all(req).await;
    });
    wait_for(&client, &slow, "suspending", |s| {
        s.status == Status::Suspending
    })
    .await;
    shut_down(&client).await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    let _ws = attach(&server, &first).await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    shut_down(&client).await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(session(&client, &slow).await.status, Status::Suspending);
    if cancel_again {
        let _ws = attach(&server, &second).await;
        wait_for(&client, &slow, "suspended", |s| {
            s.status == Status::Suspended
        })
        .await;
        tokio::time::sleep(Duration::from_secs(3)).await;
        assert!(server.is_running());
        assert_eq!(session(&client, &second).await.status, Status::Idle);
    } else {
        wait_exit(&mut server).await;
        assert_eq!(record(&store, &second)["state"], "suspended");
    }
}

/// Once an exit may have stopped child processes, a shutdown that joins it does
/// not let clients cancel it.
#[tokio::test]
async fn test_shutdown_joining_committed_exit() {
    let Some(python) = python().await else { return };
    let (_tmp, store) = store_dir();
    let (mut server, client, slow, _) =
        shutdown_fixture(&python, &store, &[("SUSPEND_TEST_SAVE_DELAY", "2")]).await;
    // Its child process puts off the suspend until the exit is committed to
    execute(&client, &slow, SPAWN).await;
    let other = server.create_client().await;
    tokio::spawn(async move {
        let mut req = SuspendAll::new(SuspendAllMode::BestEffort, SuspendReason::Host);
        req.shutdown = Some(true);
        let _ = other.suspend_all(req).await;
    });
    wait_for(&client, &slow, "suspending", |s| {
        s.status == Status::Suspending
    })
    .await;
    shut_down(&client).await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    let _ws = attach(&server, &slow).await;
    wait_exit(&mut server).await;
    assert_eq!(record(&store, &slow)["state"], "suspended");
}

/// A shutdown that stops sessions ends the wait of one that suspends them.
#[tokio::test]
async fn test_shutdown_without_suspend_ends_wait() {
    let Some(python) = python().await else { return };
    let (_tmp, store) = store_dir();
    let (mut server, client, id, pid) = shutdown_fixture(&python, &store, &[]).await;
    execute_in_background(&server, &client, &id, "import time; time.sleep(120)").await;
    shut_down(&client).await;
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert!(server.is_running());

    let req = models::ShutdownServer {
        suspend: Some(false),
    };
    let _ = client.shutdown_server(Some(req)).await.unwrap();
    wait_exit(&mut server).await;
    assert!(!alive(pid));
}

/// Nobody may be there to answer, so a shutdown doesn't wait for input.
#[tokio::test]
async fn test_shutdown_does_not_wait_for_input() {
    let Some(python) = python().await else { return };
    let (_tmp, store) = store_dir();
    let (mut server, client, id, pid) = shutdown_fixture(&python, &store, &[]).await;
    let _ws = prompt(&server, &id, "x = input('name?')").await;
    shut_down(&client).await;
    wait_exit(&mut server).await;
    assert!(!alive(pid));
}

/// A kernel that stops responding for a while is still waiting for input.
#[cfg(unix)]
#[tokio::test]
async fn test_shutdown_does_not_wait_for_input_after_offline() {
    let Some(python) = python().await else { return };
    let (_tmp, store) = store_dir();
    let (mut server, client, id, pid) = shutdown_fixture(&python, &store, &[]).await;
    let _ws = prompt(&server, &id, "x = input('name?')").await;
    for (signal, status) in [
        (libc::SIGSTOP, Status::Offline),
        (libc::SIGCONT, Status::Idle),
    ] {
        // SAFETY: plain kill(2) on a pid we own.
        #[allow(unsafe_code)]
        unsafe {
            libc::kill(pid, signal);
        }
        wait_for(&client, &id, "changed status", |s| s.status == status).await;
    }
    shut_down(&client).await;
    wait_exit(&mut server).await;
    assert!(!alive(pid));
}

async fn attach(server: &TestServer, id: &str) -> CommunicationChannel {
    let url = format!("ws://127.0.0.1:{}/sessions/{}/channels", server.port(), id);
    CommunicationChannel::create_websocket(&url).await.unwrap()
}

/// Attach to a session and run `code`, which asks for input.
async fn prompt(server: &TestServer, id: &str, code: &str) -> CommunicationChannel {
    let mut ws = attach(server, id).await;
    let mut msg = execute_msg(code);
    if let WebsocketMessage::Jupyter(msg) = &mut msg {
        msg.content["allow_stdin"] = json!(true);
    }
    ws.send_message(&msg).await.unwrap();
    assert!(ws_until(&mut ws, "input_request").await);
    ws
}

/// Code that goes on after its prompt is interrupted is waited for.
#[tokio::test]
async fn test_shutdown_waits_after_interrupted_input() {
    shutdown_after_interrupted_input(false).await;
}

#[tokio::test]
async fn test_shutdown_waits_after_input_interrupted_by_message() {
    shutdown_after_interrupted_input(true).await;
}

async fn shutdown_after_interrupted_input(by_message: bool) {
    let Some(python) = python().await else { return };
    let (_tmp, store) = store_dir();
    let (mut server, client, id, _) = shutdown_fixture(&python, &store, &[]).await;
    let code = "import time\ntry:\n    input('name?')\nexcept KeyboardInterrupt:\n    time.sleep(4)\n    a = 41";
    let mut ws = prompt(&server, &id, code).await;
    if by_message {
        let mut msg = execute_msg("");
        if let WebsocketMessage::Jupyter(msg) = &mut msg {
            msg.header.msg_type = "interrupt_request".to_string();
            msg.channel = JupyterChannel::Control;
            msg.content = json!({});
        }
        ws.send_message(&msg).await.unwrap();
        assert!(ws_until(&mut ws, "interrupt_reply").await);
    } else {
        match client.interrupt_session(id.clone()).await.unwrap() {
            kallichore_api::InterruptSessionResponse::Interrupted(_) => {}
            other => panic!("interrupt: {:?}", other),
        }
    }
    shut_down(&client).await;

    wait_exit(&mut server).await;
    let server = self::server(&store, &[]).await;
    let client = server.create_client().await;
    resume(&client, &id, None).await;
    assert_eq!(execute(&client, &id, "print(a + b)").await.trim(), "43");
}

/// A kernel that stopped responding is not waited for.
#[cfg(unix)]
#[tokio::test]
async fn test_shutdown_does_not_wait_for_offline_kernel() {
    let Some(python) = python().await else { return };
    let (_tmp, store) = store_dir();
    let (mut server, client, id, pid) = shutdown_fixture(&python, &store, &[]).await;
    // SAFETY: plain kill(2) on a pid we own.
    #[allow(unsafe_code)]
    unsafe {
        libc::kill(pid, libc::SIGSTOP);
    }
    wait_for(&client, &id, "offline", |s| s.status == Status::Offline).await;
    shut_down(&client).await;
    wait_exit(&mut server).await;
    assert!(!alive(pid));
}

#[tokio::test]
async fn test_shutdown_ends_when_busy_kernel_dies() {
    let Some(python) = python().await else { return };
    let (_tmp, store) = store_dir();
    let (mut server, client, id, _) = shutdown_fixture(&python, &store, &[]).await;
    let code = "import os, time; time.sleep(3); os._exit(1)";
    execute_in_background(&server, &client, &id, code).await;
    shut_down(&client).await;
    wait_exit(&mut server).await;
}

#[cfg(unix)]
#[tokio::test]
async fn test_sigterm_ends_wait_for_busy_session() {
    let Some(python) = python().await else { return };
    let (_tmp, store) = store_dir();
    let (mut server, client, id, pid) = shutdown_fixture(&python, &store, &[]).await;
    execute_in_background(&server, &client, &id, "import time; time.sleep(120)").await;
    shut_down(&client).await;
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert!(server.is_running());

    // SAFETY: plain kill(2) on a pid we own.
    #[allow(unsafe_code)]
    unsafe {
        libc::kill(server.pid() as i32, libc::SIGTERM);
    }
    wait_exit(&mut server).await;
    assert!(!alive(pid));
}

/// Code that starts a child process.
const SPAWN: &str = "import subprocess, sys\n\
    child = subprocess.Popen([sys.executable, '-c', 'import time; time.sleep(60)'])";

#[tokio::test]
async fn test_startup_processes_do_not_block_suspend() {
    let Some(python) = python().await else { return };
    let (_tmp, store) = store_dir();
    let server = server(&store, &[]).await;
    let client = server.create_client().await;
    // Start the kernel through a launcher, as a venv does on Windows
    let id = format!("suspend-{}", Uuid::new_v4());
    let mut session = test_kernel_session(&id, &python, &[]);
    // (which passes on the handles the kernel watches its parent with)
    let launcher =
        "import subprocess, sys; sys.exit(subprocess.call(sys.argv[1:], close_fds=False))";
    session
        .argv
        .splice(0..0, [python.clone(), "-c".into(), launcher.into()]);
    start(&client, session).await;

    let mut req = suspend_req();
    req.dry_run = Some(true);
    let check = async |req: &SuspendSession| match client
        .suspend_session(id.clone(), req.clone())
        .await
        .unwrap()
    {
        SuspendSessionResponse::DryRunResult(check) => check.blockers,
        other => panic!("{:?}", other),
    };
    let blockers = check(&req).await;
    assert!(blockers.is_empty(), "{:?}", blockers);

    execute(&client, &id, SPAWN).await;
    let child_pid = execute(&client, &id, "print(child.pid)").await;
    let blockers = check(&req).await;
    assert_eq!(blockers.len(), 1, "{:?}", blockers);
    assert_eq!(blockers[0].kind, "child_processes");
    assert!(
        blockers[0].message.contains("1 child process,"),
        "{:?}",
        blockers
    );
    let objects = blockers[0].objects.as_ref().unwrap();
    assert_eq!(objects.len(), 1, "{:?}", objects);
    let suffix = format!(" [PID {}]", child_pid.trim());
    assert!(
        objects[0].to_lowercase().contains("python") && objects[0].ends_with(&suffix),
        "{:?}",
        objects
    );
}

/// Child processes of the user's startup code are not part of the launch.
#[tokio::test]
async fn test_startup_code_child_processes_block_suspend() {
    let Some(python) = python().await else { return };
    let (_tmp, store) = store_dir();
    let server = server(&store, &[]).await;
    let client = server.create_client().await;
    let id = format!("suspend-{}", Uuid::new_v4());
    let mut session = test_kernel_session(&id, &python, &[]);
    session.argv.push(format!(
        "--IPKernelApp.exec_lines=import time; time.sleep(2)\n{}",
        SPAWN
    ));
    start(&client, session).await;
    let mut req = suspend_req();
    req.dry_run = Some(true);
    match client.suspend_session(id, req).await.unwrap() {
        SuspendSessionResponse::DryRunResult(check) => {
            assert_eq!(check.blockers.len(), 1, "{:?}", check.blockers);
            assert_eq!(check.blockers[0].kind, "child_processes");
        }
        other => panic!("{:?}", other),
    }
}

/// A shutdown that a client cancels leaves child processes alone.
#[tokio::test]
async fn test_cancelled_shutdown_keeps_child_processes() {
    let Some(python) = python().await else { return };
    let (_tmp, store) = store_dir();
    let (mut server, client, slow, _) =
        shutdown_fixture(&python, &store, &[("SUSPEND_TEST_SAVE_DELAY", "3")]).await;
    let parent = start_test_kernel(&client, &python, &[]).await;
    execute(&client, &parent, SPAWN).await;

    match client.shutdown_server(None).await.unwrap() {
        ShutdownServerResponse::ShuttingDown(_) => {}
        other => panic!("{:?}", other),
    }
    wait_for(&client, &slow, "suspending", |s| {
        s.status == Status::Suspending
    })
    .await;
    tokio::time::sleep(Duration::from_secs(1)).await;
    let url = format!(
        "ws://127.0.0.1:{}/sessions/{}/channels",
        server.port(),
        slow
    );
    let _ws = CommunicationChannel::create_websocket(&url).await.unwrap();
    wait_for(&client, &slow, "idle", |s| s.status == Status::Idle).await;
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert!(server.is_running());
    let running = execute(&client, &parent, "print(child.poll())").await;
    assert_eq!(running.trim(), "None");
}

#[tokio::test]
async fn test_child_processes_do_not_block_shutdown_suspend() {
    let Some(python) = python().await else { return };
    let (_tmp, store) = store_dir();
    let (mut server, client, id, _) = shutdown_fixture(&python, &store, &[]).await;
    execute(&client, &id, SPAWN).await;

    // They block while the server stays up
    let mut req = SuspendAll::new(SuspendAllMode::BestEffort, SuspendReason::Shutdown);
    match client.suspend_all(req.clone()).await.unwrap() {
        SuspendAllResponse::Results(result) => {
            let r = &result.results[0];
            assert_eq!(r.status, SessionSuspendResultStatus::Blocked, "{:?}", r);
            assert_eq!(r.blockers.as_ref().unwrap()[0].kind, "child_processes");
        }
        other => panic!("{:?}", other),
    }

    match client.shutdown_server(None).await.unwrap() {
        ShutdownServerResponse::ShuttingDown(_) => {}
        other => panic!("{:?}", other),
    }
    wait_exit(&mut server).await;
    assert_eq!(record(&store, &id)["state"], "suspended");

    // Resume in a new server, then exit through a suspend-all
    let mut server = self::server(&store, &[]).await;
    let client = server.create_client().await;
    resume(&client, &id, None).await;
    assert_eq!(execute(&client, &id, "print(a + b)").await.trim(), "3");
    execute(&client, &id, SPAWN).await;
    req.shutdown = Some(true);
    match client.suspend_all(req).await.unwrap() {
        SuspendAllResponse::Results(result) => {
            let r = &result.results[0];
            assert_eq!(r.status, SessionSuspendResultStatus::Suspended, "{:?}", r);
        }
        other => panic!("{:?}", other),
    }
    wait_exit(&mut server).await;
    assert_eq!(record(&store, &id)["state"], "suspended");
}

#[cfg(unix)]
#[tokio::test]
async fn test_sigterm_suspends() {
    let Some(python) = python().await else { return };
    let (_tmp, store) = store_dir();
    let (mut server, _client, id, pid) = shutdown_fixture(&python, &store, &[]).await;
    // SAFETY: plain kill(2) on a pid we own.
    #[allow(unsafe_code)]
    unsafe {
        libc::kill(server.pid() as i32, libc::SIGTERM);
    }
    wait_exit(&mut server).await;
    assert!(!alive(pid));
    let r = record(&store, &id);
    assert_eq!(
        (r["state"].as_str(), r["reason"].as_str()),
        (Some("suspended"), Some("shutdown"))
    );
}

/// A shutdown that can't be cancelled saves sessions with child processes
/// alongside the others.
#[cfg(unix)]
#[tokio::test]
async fn test_sigterm_suspends_in_parallel() {
    let Some(python) = python().await else { return };
    let (_tmp, store) = store_dir();
    let slow = [("SUSPEND_TEST_SAVE_DELAY", "3")];
    let (mut server, client, id, _) = shutdown_fixture(&python, &store, &slow).await;
    let parent = start_test_kernel(&client, &python, &slow).await;
    execute(&client, &parent, SPAWN).await;
    execute(&client, &parent, "a = 1").await;
    // SAFETY: plain kill(2) on a pid we own.
    #[allow(unsafe_code)]
    unsafe {
        libc::kill(server.pid() as i32, libc::SIGTERM);
    }
    wait_for(&client, &parent, "suspending", |s| {
        s.status == Status::Suspending
    })
    .await;
    assert_eq!(session(&client, &id).await.status, Status::Suspending);
    wait_exit(&mut server).await;
    for id in [&id, &parent] {
        assert_eq!(record(&store, id)["state"], "suspended");
    }
}

#[tokio::test]
async fn test_idle_shutdown_suspends() {
    let Some(python) = python().await else { return };
    let (_tmp, store) = store_dir();
    let mut server = server(
        &store,
        &["--shutdown-action", "suspend", "--idle-shutdown-hours", "0"],
    )
    .await;
    let client = server.create_client().await;
    set_grace(&client, 3600).await;
    let id = start_test_kernel(&client, &python, &[]).await;
    execute(&client, &id, "a = 1").await;
    // Zero hours means a 30 second idle check
    wait_exit(&mut server).await;
    let r = record(&store, &id);
    assert_eq!(
        (r["state"].as_str(), r["reason"].as_str()),
        (Some("suspended"), Some("idle"))
    );
}

#[tokio::test]
async fn test_no_client_grace() {
    let Some(python) = python().await else { return };
    let (_tmp, store) = store_dir();
    let (mut server, client, id, _) = shutdown_fixture(&python, &store, &[]).await;
    let url = format!("ws://127.0.0.1:{}/sessions/{}/channels", server.port(), id);
    let ws = CommunicationChannel::create_websocket(&url).await.unwrap();
    set_grace(&client, 2).await;

    // A connected client keeps the server up
    tokio::time::sleep(Duration::from_secs(4)).await;
    assert!(server.is_running());
    assert_eq!(session(&client, &id).await.status, Status::Idle);

    drop(ws);
    wait_exit(&mut server).await;
    let r = record(&store, &id);
    assert_eq!(
        (r["state"].as_str(), r["reason"].as_str()),
        (Some("suspended"), Some("shutdown"))
    );
}

#[tokio::test]
async fn test_no_client_grace_with_exit() {
    let Some(python) = python().await else { return };
    let (_tmp, store) = store_dir();
    let mut server = server(&store, &[]).await;
    let client = server.create_client().await;
    let id = start_test_kernel(&client, &python, &[]).await;
    let pid = session(&client, &id).await.process_id.unwrap();
    let url = format!("ws://127.0.0.1:{}/sessions/{}/channels", server.port(), id);
    let ws = CommunicationChannel::create_websocket(&url).await.unwrap();
    set_grace(&client, 2).await;
    drop(ws);
    wait_exit(&mut server).await;
    assert!(!alive(pid));
    assert!(!session_dir(&store, &id).exists());
}

#[tokio::test]
async fn test_no_client_grace_waits_for_resume() {
    let Some(python) = python().await else { return };
    let (_tmp, store) = store_dir();
    let server = server(&store, &[]).await;
    let client = server.create_client().await;
    let id = start_test_kernel(&client, &python, &[("SUSPEND_TEST_PREPARE_DELAY", "4")]).await;
    suspend(&client, &id).await;
    tokio::join!(resume(&client, &id, None), async {
        // Once the resume is under way
        tokio::time::sleep(Duration::from_millis(500)).await;
        set_grace(&client, 1).await;
    });
}

#[tokio::test]
async fn test_resume_finishes_without_its_client() {
    let Some(python) = python().await else { return };
    let (_tmp, store) = store_dir();
    let server = server(&store, &[]).await;
    let client = server.create_client().await;
    let id = start_test_kernel(&client, &python, &[("SUSPEND_TEST_PREPARE_DELAY", "4")]).await;
    execute(&client, &id, "a = 1").await;
    suspend(&client, &id).await;

    let gone = server.create_client().await;
    let call = gone.resume_session(id.clone(), None);
    assert!(tokio::time::timeout(Duration::from_secs(3), call)
        .await
        .is_err());
    drop(gone);
    wait_for(&client, &id, "prepared", |s| {
        s.restore
            .as_ref()
            .is_some_and(|r| r.state == models::RestoreProgressState::Paused)
    })
    .await;
}

async fn reassign(
    client: &Client,
    id: &str,
    req: models::ReassignSession,
) -> ReassignSessionResponse {
    client.reassign_session(id.to_string(), req).await.unwrap()
}

#[tokio::test]
async fn test_reassign() {
    let Some(python) = python().await else { return };
    let (_tmp, store) = store_dir();
    let server = server(&store, &["--instance-id", "inst-b"]).await;
    let client = server.create_client().await;
    let id = start_test_kernel(&client, &python, &[]).await;
    execute(&client, &id, "a = 7").await;

    let mut req = models::ReassignSession::new();
    req.workspace_key = Some("file:///other".to_string());
    req.client_metadata = Some(json!({ "sessionName": "adopted" }));
    match reassign(&client, &id, req.clone()).await {
        ReassignSessionResponse::InvalidRequest(e) => assert_eq!(e.code, "invalid_state"),
        other => panic!("running: {:?}", other),
    }
    match reassign(&client, "no-such-session", req.clone()).await {
        ReassignSessionResponse::SessionNotFound => {}
        other => panic!("unknown: {:?}", other),
    }

    suspend(&client, &id).await;
    // A field from a newer version must survive the rewrite
    let path = session_dir(&store, &id).join("session.json");
    let mut r = record(&store, &id);
    r["x_future"] = json!(1);
    std::fs::write(&path, serde_json::to_vec(&r).unwrap()).unwrap();

    match reassign(&client, &id, req).await {
        ReassignSessionResponse::Reassigned(s) => {
            assert_eq!(s.status, Status::Suspended);
            assert_eq!(s.workspace_key.as_deref(), Some("file:///other"));
            assert_eq!(s.instance_id.as_deref(), Some("inst-b"));
        }
        other => panic!("reassign: {:?}", other),
    }
    let r = record(&store, &id);
    assert_eq!(r["workspace_id"], "file:///other");
    assert_eq!(r["client_metadata"]["sessionName"], "adopted");
    assert_eq!(r["x_future"], 1);

    // Without client_metadata the stored metadata is kept; no workspace means no folder
    match reassign(&client, &id, models::ReassignSession::new()).await {
        ReassignSessionResponse::Reassigned(s) => {
            assert_eq!(s.workspace_key, None);
            assert_eq!(s.client_metadata.unwrap()["sessionName"], "adopted");
        }
        other => panic!("reassign: {:?}", other),
    }
    let ListSessionsResponse::ListOfActiveSessions(listed) = client.list_sessions().await.unwrap();
    let s = listed.sessions.iter().find(|s| s.session_id == id).unwrap();
    assert_eq!(s.workspace_key, None);
    assert!(!session_dir(&store, &id).join("lock").exists());

    resume(&client, &id, None).await;
    assert_eq!(execute(&client, &id, "print(a)").await.trim(), "7");
}

async fn update_metadata(
    client: &Client,
    id: &str,
    metadata: serde_json::Value,
) -> UpdateClientMetadataResponse {
    client
        .update_client_metadata(id.to_string(), models::UpdateClientMetadata::new(metadata))
        .await
        .unwrap()
}

#[tokio::test]
async fn test_update_client_metadata() {
    let Some(python) = python().await else { return };
    let (_tmp, store) = store_dir();
    let first = server(&store, &[]).await;
    let client = first.create_client().await;
    let id = start_test_kernel(&client, &python, &[]).await;

    match update_metadata(&client, "no-such-session", json!({})).await {
        UpdateClientMetadataResponse::SessionNotFound => {}
        other => panic!("unknown: {:?}", other),
    }

    // A running session's metadata is listed, and kept when it suspends
    match update_metadata(&client, &id, json!({ "notebook": "renamed.ipynb" })).await {
        UpdateClientMetadataResponse::Updated(s) => {
            assert_eq!(s.client_metadata.unwrap()["notebook"], "renamed.ipynb")
        }
        other => panic!("running: {:?}", other),
    }
    suspend(&client, &id).await;
    assert_eq!(
        record(&store, &id)["client_metadata"]["notebook"],
        "renamed.ipynb"
    );

    // A suspended session's record changes too
    match update_metadata(&client, &id, json!({ "notebook": "moved.ipynb" })).await {
        UpdateClientMetadataResponse::Updated(s) => assert_eq!(s.status, Status::Suspended),
        other => panic!("suspended: {:?}", other),
    }
    assert_eq!(
        record(&store, &id)["client_metadata"]["notebook"],
        "moved.ipynb"
    );
    let ListSessionsResponse::ListOfActiveSessions(listed) = client.list_sessions().await.unwrap();
    let s = listed.sessions.iter().find(|s| s.session_id == id).unwrap();
    assert_eq!(
        s.client_metadata.as_ref().unwrap()["notebook"],
        "moved.ipynb"
    );

    // A record another live server holds is left alone
    let lock_path = session_dir(&store, &id).join("lock");
    let lock = json!({
        "server_id": "other", "pid": std::process::id(), "host": "elsewhere",
        "acquired": chrono::Utc::now(), "heartbeat": chrono::Utc::now(),
    });
    std::fs::write(&lock_path, lock.to_string()).unwrap();
    match update_metadata(&client, &id, json!({ "notebook": "theirs.ipynb" })).await {
        UpdateClientMetadataResponse::InvalidRequest(e) => assert_eq!(e.code, "invalid_state"),
        other => panic!("held elsewhere: {:?}", other),
    }
    assert_eq!(
        record(&store, &id)["client_metadata"]["notebook"],
        "moved.ipynb"
    );
    std::fs::remove_file(&lock_path).unwrap();

    // The resumed session keeps it
    resume(&client, &id, None).await;
    assert_eq!(
        session(&client, &id).await.client_metadata.unwrap()["notebook"],
        "moved.ipynb"
    );
}

async fn restore_action(client: &Client, id: &str, action: RestoreActionAction, names: &[&str]) {
    let mut req = RestoreAction::new(action);
    req.names = Some(names.iter().map(|n| n.to_string()).collect());
    match client.restore_session(id.to_string(), req).await.unwrap() {
        RestoreSessionResponse::Done(_) => {}
        other => panic!("restore: {:?}", other),
    }
}

#[tokio::test]
async fn test_partial_restore_ends_when_failures_are_dealt_with() {
    let Some(python) = python().await else { return };
    let (_tmp, store) = store_dir();
    let server = server(&store, &[]).await;
    let client = server.create_client().await;
    let id = start_test_kernel(&client, &python, &[]).await;
    execute(&client, &id, "a = 1\nb = 2\nc = 3").await;
    suspend(&client, &id).await;

    // Corrupt b and c, keeping b's good copy
    let dir = session_dir(&store, &id).join(record(&store, &id)["kernel_dir"].as_str().unwrap());
    let manifest: serde_json::Value =
        serde_json::from_slice(&std::fs::read(dir.join("manifest.json")).unwrap()).unwrap();
    let file = |name: &str| {
        let objects = manifest["objects"].as_array().unwrap();
        let entry = objects.iter().find(|o| o["name"] == name).unwrap();
        dir.join(entry["file"].as_str().unwrap())
    };
    let good_b = std::fs::read(file("b")).unwrap();
    std::fs::write(file("b"), b"garbage").unwrap();
    std::fs::write(file("c"), b"garbage").unwrap();

    resume(&client, &id, None).await;
    let url = format!("ws://127.0.0.1:{}/sessions/{}/channels", server.port(), id);
    let mut ws = CommunicationChannel::create_websocket(&url).await.unwrap();
    restore_action(&client, &id, RestoreActionAction::Load, &[]).await;
    wait_for(&client, &id, "partial", |s| {
        s.restore.as_ref().is_some_and(|r| {
            r.state == models::RestoreProgressState::Complete && r.failed_objects == 2
        })
    })
    .await;

    // Retry b after fixing it; the snapshot stays while c has failed
    std::fs::write(file("b"), good_b).unwrap();
    restore_action(&client, &id, RestoreActionAction::Load, &["b"]).await;
    wait_for(&client, &id, "b loaded", |s| {
        s.restore.as_ref().is_some_and(|r| r.failed_objects == 1)
    })
    .await;
    assert!(session_dir(&store, &id).join("lock").exists());

    // Discarding the last failure ends the restore
    restore_action(&client, &id, RestoreActionAction::Discard, &["c"]).await;
    wait_for(&client, &id, "restore over", |s| {
        s.restore.is_none() && s.suspend.is_none()
    })
    .await;
    assert!(!session_dir(&store, &id).exists(), "snapshot not deleted");
    assert_eq!(
        last_restore_progress(&mut ws).await,
        (Some("complete".to_string()), Some(0))
    );
    assert_eq!(execute(&client, &id, "print(a + b)").await.trim(), "3");
}

/// The state and failure count of the last restore progress on `ws`.
async fn last_restore_progress(ws: &mut CommunicationChannel) -> (Option<String>, Option<i64>) {
    let mut last = None;
    while let Ok(Ok(Some(text))) =
        tokio::time::timeout(Duration::from_millis(500), ws.receive_message()).await
    {
        let v: serde_json::Value = serde_json::from_str(&text).unwrap_or_default();
        if let Some(p) = find_key(&v, "failed_objects") {
            last = Some(p.clone());
        }
    }
    let last = last.expect("no restore progress");
    (
        last["state"].as_str().map(str::to_string),
        last["failed_objects"].as_i64(),
    )
}

/// The first object in `v` that has `key`.
fn find_key<'a>(v: &'a serde_json::Value, key: &str) -> Option<&'a serde_json::Value> {
    match v {
        serde_json::Value::Object(map) if map.contains_key(key) => Some(v),
        serde_json::Value::Object(map) => map.values().find_map(|c| find_key(c, key)),
        serde_json::Value::Array(items) => items.iter().find_map(|c| find_key(c, key)),
        _ => None,
    }
}

async fn restart(client: &Client, id: &str) {
    for tries in 1.. {
        match client.restart_session(id.to_string(), None).await.unwrap() {
            kallichore_api::RestartSessionResponse::Restarted(_) => break,
            kallichore_api::RestartSessionResponse::RestartFailed(e)
                if port_taken(&e) && tries < START_TRIES => {}
            other => panic!("restart: {:?}", other),
        }
    }
    wait_for(client, id, "idle", |s| s.status == Status::Idle).await;
}

#[tokio::test]
async fn test_restart_suspended() {
    let Some(python) = python().await else { return };
    let (_tmp, store) = store_dir();
    let server = server(&store, &[]).await;
    let client = server.create_client().await;
    let id = start_test_kernel(&client, &python, &[]).await;
    execute(&client, &id, "a = 1").await;
    let _ = update_metadata(&client, &id, json!({ "notebook": "renamed.ipynb" })).await;
    suspend(&client, &id).await;

    restart(&client, &id).await;
    assert!(!session_dir(&store, &id).exists(), "snapshot not deleted");
    let s = session(&client, &id).await;
    assert!(s.suspend.is_none() && s.restore.is_none());
    assert_eq!(s.client_metadata.unwrap()["notebook"], "renamed.ipynb");
    assert_eq!(
        execute(&client, &id, "print('a' in dir())").await.trim(),
        "False"
    );
}

#[tokio::test]
async fn test_delete_after_resumed_elsewhere() {
    let Some(python) = python().await else { return };
    let (_tmp, store) = store_dir();
    let first = server(&store, &[]).await;
    let client = first.create_client().await;
    let id = start_test_kernel(&client, &python, &[]).await;
    suspend(&client, &id).await;

    let second = server(&store, &[]).await;
    let other = second.create_client().await;
    resume(&other, &id, None).await;
    wait_for(&other, &id, "restore complete", |s| s.restore.is_none()).await;
    assert!(!session_dir(&store, &id).exists(), "snapshot not deleted");

    // The first server still has the session, suspended, with nothing stored
    match client.delete_session(id.clone()).await.unwrap() {
        kallichore_api::DeleteSessionResponse::SessionDeleted(_) => {}
        other => panic!("delete: {:?}", other),
    }
}

#[tokio::test]
async fn test_restart_during_partial_restore() {
    let Some(python) = python().await else { return };
    let (_tmp, store) = store_dir();
    let server = server(&store, &[]).await;
    let client = server.create_client().await;
    let id = start_test_kernel(&client, &python, &[]).await;
    execute(&client, &id, "a = 1\nb = 2").await;
    suspend(&client, &id).await;
    let dir = session_dir(&store, &id).join(record(&store, &id)["kernel_dir"].as_str().unwrap());
    let manifest: serde_json::Value =
        serde_json::from_slice(&std::fs::read(dir.join("manifest.json")).unwrap()).unwrap();
    for entry in manifest["objects"].as_array().unwrap() {
        if entry["name"] == "b" {
            std::fs::write(dir.join(entry["file"].as_str().unwrap()), b"garbage").unwrap();
        }
    }
    resume(&client, &id, None).await;
    restore_action(&client, &id, RestoreActionAction::Load, &[]).await;
    wait_for(&client, &id, "partial", |s| {
        s.restore.as_ref().is_some_and(|r| r.failed_objects == 1)
    })
    .await;

    restart(&client, &id).await;
    assert!(!session_dir(&store, &id).exists(), "snapshot not deleted");
    let s = session(&client, &id).await;
    assert!(s.suspend.is_none() && s.restore.is_none());
    assert_eq!(
        execute(&client, &id, "print('a' in dir())").await.trim(),
        "False"
    );
}

#[tokio::test]
async fn test_no_client_grace_with_nothing_running() {
    let Some(python) = python().await else { return };
    let (_tmp, store) = store_dir();
    let mut server = server(&store, &[]).await;
    let client = server.create_client().await;
    let id = start_test_kernel(&client, &python, &[]).await;
    execute(&client, &id, "a = 1").await;
    suspend(&client, &id).await;
    set_grace(&client, 2).await;
    wait_exit(&mut server).await;
    assert_eq!(record(&store, &id)["state"], "suspended");

    // A server with no sessions at all
    let mut server = self::server(&store, &[]).await;
    set_grace(&server.create_client().await, 2).await;
    wait_exit(&mut server).await;
}

/// A server that suspends sessions after two idle, disconnected seconds.
async fn idle_suspend_server(store: &Path, extra: &[&str]) -> TestServer {
    let mut args = vec!["--idle-suspend-seconds", "2"];
    args.extend_from_slice(extra);
    server(store, &args).await
}

#[tokio::test]
async fn test_idle_suspend() {
    let Some(python) = python().await else { return };
    let (_tmp, store) = store_dir();
    let mut server = idle_suspend_server(&store, &["--no-client-grace", "0"]).await;
    let client = server.create_client().await;
    let connected = start_test_kernel(&client, &python, &[]).await;
    let ws = attach(&server, &connected).await;
    let busy = start_test_kernel(&client, &python, &[]).await;
    execute_in_background(&server, &client, &busy, &until_released(&store)).await;
    let idle = start_test_kernel(&client, &python, &[]).await;
    execute(&client, &idle, "a = 1").await;

    // Only the session that is both idle and disconnected
    let s = wait_for(&client, &idle, "suspended", |s| {
        s.status == Status::Suspended
    })
    .await;
    assert_eq!(s.suspend.unwrap().reason, SuspendReason::Idle);
    tokio::time::sleep(Duration::from_secs(3)).await;
    assert_eq!(session(&client, &connected).await.status, Status::Idle);
    assert_eq!(session(&client, &busy).await.status, Status::Busy);

    // The time since the client left counts, not only the time since code ran
    drop(ws);
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert_eq!(session(&client, &connected).await.status, Status::Idle);
    release(&store);
    for id in [&connected, &busy] {
        wait_for(&client, id, "suspended", |s| s.status == Status::Suspended).await;
    }
    assert!(server.is_running());
    resume(&client, &idle, None).await;
    assert_eq!(execute(&client, &idle, "print(a)").await.trim(), "1");
}

#[tokio::test]
async fn test_idle_suspend_then_exit() {
    let Some(python) = python().await else { return };
    let (_tmp, store) = store_dir();
    let mut server = idle_suspend_server(&store, &["--no-client-grace", "1"]).await;
    let client = server.create_client().await;
    let id = start_test_kernel(&client, &python, &[]).await;
    execute_in_background(&server, &client, &id, &until_released(&store)).await;
    tokio::time::sleep(Duration::from_secs(4)).await;
    assert!(server.is_running());

    release(&store);
    wait_exit(&mut server).await;
    let r = record(&store, &id);
    assert_eq!(
        (r["state"].as_str(), r["reason"].as_str()),
        (Some("suspended"), Some("idle"))
    );
}

#[tokio::test]
async fn test_idle_suspend_blocked() {
    let Some(python) = python().await else { return };
    let (_tmp, store) = store_dir();
    let mut server = idle_suspend_server(&store, &["--no-client-grace", "1"]).await;
    let client = server.create_client().await;
    let too_big = [("SUSPEND_TEST_ESTIMATE", "1000000000000000")];
    let id = start_test_kernel(&client, &python, &too_big).await;
    let pid = session(&client, &id).await.process_id.unwrap();

    // Kept by default, which also keeps the server
    tokio::time::sleep(Duration::from_secs(6)).await;
    assert!(server.is_running());
    assert_eq!(session(&client, &id).await.status, Status::Idle);

    let mut config = models::ServerConfiguration::new();
    config.idle_suspend_blocked = Some(models::BlockedAction::Stop);
    match client.set_server_configuration(config).await.unwrap() {
        SetServerConfigurationResponse::ConfigurationUpdated(_) => {}
        other => panic!("configure: {:?}", other),
    }
    wait_exit(&mut server).await;
    assert!(!alive(pid));
    assert!(!session_dir(&store, &id).exists());
}

/// Stopping blocked sessions saves the ones that only child processes block.
#[cfg(unix)]
#[tokio::test]
async fn test_idle_suspend_stops_child_processes() {
    let Some(python) = python().await else { return };
    let (_tmp, store) = store_dir();
    let mut server = idle_suspend_server(
        &store,
        &["--no-client-grace", "1", "--idle-suspend-blocked", "stop"],
    )
    .await;
    let client = server.create_client().await;
    let id = start_test_kernel(&client, &python, &[]).await;
    execute(&client, &id, SPAWN).await;
    wait_exit(&mut server).await;
    assert_eq!(record(&store, &id)["state"], "suspended");
}

/// Collect the `ename` of every execute reply on `ws` for `wait`.
async fn ws_replies(ws: &mut CommunicationChannel, wait: Duration) -> Vec<(String, String)> {
    let mut replies = vec![];
    let deadline = Instant::now() + wait;
    while Instant::now() < deadline {
        if let Ok(Ok(Some(text))) =
            tokio::time::timeout(Duration::from_millis(200), ws.receive_message()).await
        {
            let v: serde_json::Value = serde_json::from_str(&text).unwrap_or_default();
            if v["header"]["msg_type"] == "execute_reply" {
                replies.push((
                    v["parent_header"]["msg_id"]
                        .as_str()
                        .unwrap_or_default()
                        .to_string(),
                    v["content"]["ename"]
                        .as_str()
                        .unwrap_or_default()
                        .to_string(),
                ));
            }
        }
    }
    replies
}

#[tokio::test]
async fn test_no_execution_lost_after_saving() {
    let Some(python) = python().await else { return };
    let (_tmp, store) = store_dir();
    let server = server(&store, &[]).await;
    let client = server.create_client().await;
    let id = start_test_kernel(&client, &python, &[("SUSPEND_TEST_EXIT_DELAY", "3")]).await;
    execute(&client, &id, "a = 1").await;
    let url = format!("ws://127.0.0.1:{}/sessions/{}/channels", server.port(), id);
    let mut ws = CommunicationChannel::create_websocket(&url).await.unwrap();

    match client
        .suspend_session(id.clone(), suspend_req())
        .await
        .unwrap()
    {
        SuspendSessionResponse::SuspendStarted(_) => {}
        other => panic!("suspend: {:?}", other),
    }
    // The suspend is recorded before the kernel, which is slow to exit, has gone
    let s = wait_for(&client, &id, "saved", |s| {
        s.suspend.as_ref().is_some_and(|i| i.disk_bytes.is_some())
    })
    .await;
    assert_eq!(s.status, Status::Suspending);
    let info = s.suspend.unwrap();
    assert!(info.disk_bytes.unwrap() > 0);
    assert_eq!(info.object_count, Some(1));
    assert_eq!(record(&store, &id)["state"], "suspended");
    let mut sent = vec![];
    for _ in 0..2 {
        let msg = execute_msg("print('stale')");
        if let WebsocketMessage::Jupyter(m) = &msg {
            sent.push(m.header.msg_id.clone());
        }
        ws.send_message(&msg).await.unwrap();
    }
    wait_for(&client, &id, "suspended", |s| s.status == Status::Suspended).await;
    let msg = execute_msg("print('stale')");
    if let WebsocketMessage::Jupyter(m) = &msg {
        sent.push(m.header.msg_id.clone());
    }
    ws.send_message(&msg).await.unwrap();

    let replies = ws_replies(&mut ws, Duration::from_secs(3)).await;
    for id in &sent {
        assert!(
            replies
                .iter()
                .any(|(p, e)| p == id && e == "SessionSuspended"),
            "no SessionSuspended reply for {}: {:?}",
            id,
            replies
        );
    }

    // Nothing stale runs after resuming
    resume(&client, &id, None).await;
    assert!(ws_replies(&mut ws, Duration::from_secs(2)).await.is_empty());
}

#[tokio::test]
async fn test_comm_traffic_does_not_block_suspend() {
    let Some(python) = python().await else { return };
    let (_tmp, store) = store_dir();
    let server = server(&store, &[]).await;
    let client = server.create_client().await;
    let id = start_test_kernel(&client, &python, &[]).await;
    execute(&client, &id, "a = 1").await;
    let url = format!("ws://127.0.0.1:{}/sessions/{}/channels", server.port(), id);
    let mut ws = CommunicationChannel::create_websocket(&url).await.unwrap();

    // The kernel is busy handling a comm_open for 3 seconds
    let comm_open = WebsocketMessage::Jupyter(JupyterMessage {
        header: JupyterMessageHeader {
            msg_id: Uuid::new_v4().to_string(),
            msg_type: "comm_open".to_string(),
        },
        parent_header: None,
        channel: JupyterChannel::Shell,
        content: json!({"comm_id": Uuid::new_v4().to_string(),
            "target_name": "suspend_test_slow", "data": {}}),
        metadata: json!({}),
        buffers: vec![],
    });
    ws.send_message(&comm_open).await.unwrap();
    wait_for(&client, &id, "busy", |s| s.status == Status::Busy).await;

    let mut req = suspend_req();
    req.dry_run = Some(true);
    match client.suspend_session(id.clone(), req).await.unwrap() {
        SuspendSessionResponse::DryRunResult(check) => {
            assert!(check.blockers.is_empty(), "{:?}", check.blockers)
        }
        other => panic!("dry run: {:?}", other),
    }
    assert_eq!(session(&client, &id).await.status, Status::Busy);

    // Running code still blocks
    wait_for(&client, &id, "idle", |s| s.status == Status::Idle).await;
    ws.send_message(&execute_msg("import time; time.sleep(3)"))
        .await
        .unwrap();
    wait_for(&client, &id, "busy", |s| s.status == Status::Busy).await;
    let mut req = suspend_req();
    req.dry_run = Some(true);
    match client.suspend_session(id.clone(), req).await.unwrap() {
        SuspendSessionResponse::DryRunResult(check)
        | SuspendSessionResponse::TheSessionCannotBeSuspended(check) => {
            assert_eq!(check.blockers[0].kind, "busy")
        }
        other => panic!("dry run: {:?}", other),
    }
}

#[tokio::test]
async fn test_cancel_on_attach() {
    let Some(python) = python().await else { return };
    let (_tmp, store) = store_dir();
    let (mut server, client, id, _) =
        shutdown_fixture(&python, &store, &[("SUSPEND_TEST_SAVE_DELAY", "2")]).await;
    let url = format!("ws://127.0.0.1:{}/sessions/{}/channels", server.port(), id);

    // POST /shutdown with the configured action (suspend)
    match client.shutdown_server(None).await.unwrap() {
        ShutdownServerResponse::ShuttingDown(_) => {}
        other => panic!("{:?}", other),
    }
    wait_for(&client, &id, "suspending", |s| {
        s.status == Status::Suspending
    })
    .await;
    let ws = CommunicationChannel::create_websocket(&url).await.unwrap();
    wait_for(&client, &id, "idle", |s| s.status == Status::Idle).await;
    tokio::time::sleep(Duration::from_secs(3)).await;
    assert!(
        server.is_running(),
        "server exited after a cancelled shutdown"
    );
    assert!(!session_dir(&store, &id).exists());
    assert_eq!(execute(&client, &id, "print(a + b)").await.trim(), "3");
    drop(ws);

    // A Workbench-style strict suspend-all with shutdown
    let other = server.create_client().await;
    let mut req = SuspendAll::new(SuspendAllMode::Strict, SuspendReason::Host);
    req.shutdown = Some(true);
    let call = tokio::spawn(async move { other.suspend_all(req).await.unwrap() });
    wait_for(&client, &id, "suspending", |s| {
        s.status == Status::Suspending
    })
    .await;
    let _ws = CommunicationChannel::create_websocket(&url).await.unwrap();
    match call.await.unwrap() {
        SuspendAllResponse::Results(result) => {
            assert_eq!(result.cancelled, Some(true));
            assert_eq!(result.exiting, Some(false));
            assert_eq!(
                result.results[0].status,
                SessionSuspendResultStatus::Cancelled
            );
        }
        other => panic!("{:?}", other),
    }
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert!(server.is_running());
    assert_eq!(session(&client, &id).await.status, Status::Idle);

    // A user suspend is not cancelled by attaching
    drop(_ws);
    suspend(&client, &id).await;
    let _ws = CommunicationChannel::create_websocket(&url).await.unwrap();
    assert_eq!(session(&client, &id).await.status, Status::Suspended);
}

fn execute_msg(code: &str) -> WebsocketMessage {
    WebsocketMessage::Jupyter(JupyterMessage {
        header: JupyterMessageHeader {
            msg_id: Uuid::new_v4().to_string(),
            msg_type: "execute_request".to_string(),
        },
        parent_header: None,
        channel: JupyterChannel::Shell,
        content: json!({"code": code, "silent": false, "store_history": false,
            "user_expressions": {}, "allow_stdin": false, "stop_on_error": true}),
        metadata: json!({}),
        buffers: vec![],
    })
}

async fn ws_until(ws: &mut CommunicationChannel, needle: &str) -> bool {
    let deadline = Instant::now() + Duration::from_secs(30);
    while Instant::now() < deadline {
        if let Ok(Ok(Some(text))) =
            tokio::time::timeout(Duration::from_millis(500), ws.receive_message()).await
        {
            if text.contains(needle) {
                return true;
            }
        }
    }
    false
}

#[tokio::test]
async fn test_executions_held_while_suspending() {
    let Some(python) = python().await else { return };
    let (_tmp, store) = store_dir();
    let server = server(&store, &[]).await;
    let client = server.create_client().await;
    let id = start_test_kernel(&client, &python, &[("SUSPEND_TEST_SAVE_DELAY", "1")]).await;
    execute(&client, &id, "a = 1\nb = 2").await;
    let url = format!("ws://127.0.0.1:{}/sessions/{}/channels", server.port(), id);
    let mut ws = CommunicationChannel::create_websocket(&url).await.unwrap();

    match client
        .suspend_session(id.clone(), suspend_req())
        .await
        .unwrap()
    {
        SuspendSessionResponse::SuspendStarted(_) => {}
        other => panic!("suspend: {:?}", other),
    }
    ws.send_message(&execute_msg("print('should not run')"))
        .await
        .unwrap();
    let s = session(&client, &id).await;
    assert_eq!(s.status, Status::Suspending);

    // REST executions are refused outright
    match client
        .execute_code(id.clone(), ExecuteRequest::new("1".to_string()))
        .await
        .unwrap()
    {
        ExecuteCodeResponse::InvalidRequest(e) => assert_eq!(e.code, "session_not_ready"),
        other => panic!("{:?}", other),
    }
    assert!(
        ws_until(&mut ws, "SessionSuspended").await,
        "held execute not answered"
    );
    wait_for(&client, &id, "suspended", |s| s.status == Status::Suspended).await;
}

#[tokio::test]
async fn test_control_status_does_not_release_queue() {
    let Some(python) = python().await else { return };
    let (_tmp, store) = store_dir();
    let server = server(&store, &[]).await;
    let client = server.create_client().await;
    let id = start_test_kernel(&client, &python, &[]).await;
    let url = format!("ws://127.0.0.1:{}/sessions/{}/channels", server.port(), id);
    let mut ws = CommunicationChannel::create_websocket(&url).await.unwrap();

    ws.send_message(&execute_msg("import time; time.sleep(3)"))
        .await
        .unwrap();
    ws.send_message(&execute_msg("print('second')"))
        .await
        .unwrap();
    wait_for(&client, &id, "busy", |s| s.status == Status::Busy).await;

    // A control request's busy/idle must not touch the session or its queue
    let mut req = suspend_req();
    req.dry_run = Some(true);
    match client.suspend_session(id.clone(), req).await.unwrap() {
        SuspendSessionResponse::DryRunResult(check)
        | SuspendSessionResponse::TheSessionCannotBeSuspended(check) => {
            assert_eq!(check.blockers[0].kind, "busy")
        }
        other => panic!("{:?}", other),
    }
    let mut ws_req = execute_msg("");
    if let WebsocketMessage::Jupyter(msg) = &mut ws_req {
        msg.channel = JupyterChannel::Control;
        msg.header.msg_type = "suspend_request".to_string();
        msg.content = json!({ "version": 1, "action": "check" });
    }
    ws.send_message(&ws_req).await.unwrap();
    tokio::time::sleep(Duration::from_millis(1000)).await;
    let s = session(&client, &id).await;
    assert_eq!(s.status, Status::Busy);
    assert_eq!(s.execution_queue.length, 1);
}

#[tokio::test]
async fn test_safe_point_timeout() {
    let Some(python) = python().await else { return };
    let (_tmp, store) = store_dir();
    let server = server(&store, &[]).await;
    let client = server.create_client().await;
    let id = start_test_kernel(&client, &python, &[("SUSPEND_TEST_HANG", "1")]).await;
    match client
        .suspend_session(id.clone(), suspend_req())
        .await
        .unwrap()
    {
        SuspendSessionResponse::SuspendStarted(_) => {}
        other => panic!("suspend: {:?}", other),
    }
    wait_for(&client, &id, "idle", |s| s.status == Status::Idle).await;
    assert!(!session_dir(&store, &id).exists());
}

#[tokio::test]
async fn test_second_server_cannot_take_a_resuming_session() {
    let Some(python) = python().await else { return };
    let (_tmp, store) = store_dir();
    let first = server(&store, &[]).await;
    let client = first.create_client().await;
    let id = start_test_kernel(&client, &python, &[]).await;
    execute(&client, &id, "a = 1").await;
    suspend(&client, &id).await;
    resume(&client, &id, None).await;
    assert!(session_dir(&store, &id).join("lock").exists());

    let second = server(&store, &[]).await;
    let other = second.create_client().await;
    match other.resume_session(id.clone(), None).await.unwrap() {
        ResumeSessionResponse::InvalidRequest(e) => assert_eq!(e.code, "invalid_state"),
        other => panic!("resume from a second server: {:?}", other),
    }
    let listed = match other.list_sessions().await.unwrap() {
        ListSessionsResponse::ListOfActiveSessions(list) => list.sessions,
    };
    // Listed with its recorded state, but nothing can be done to it here
    let s = listed.iter().find(|s| s.session_id == id).expect("listed");
    assert_eq!(s.status, Status::Suspended);
    assert_eq!(
        s.suspend.as_ref().unwrap().state,
        Some(models::SuspendInfoState::Resuming)
    );
    assert_eq!(s.can_suspend, Some(false));
    assert_eq!(
        session(&other, &id).await.suspend.unwrap().state,
        Some(models::SuspendInfoState::Resuming)
    );
    match other.delete_session(id.clone()).await.unwrap() {
        kallichore_api::DeleteSessionResponse::FailedToDeleteSession(e) => {
            assert_eq!(e.code, "invalid_state")
        }
        other => panic!("delete from a second server: {:?}", other),
    }
    match other
        .suspend_session(id.clone(), suspend_req())
        .await
        .unwrap()
    {
        SuspendSessionResponse::InvalidRequest(e) => assert_eq!(e.code, "invalid_state"),
        other => panic!("suspend from a second server: {:?}", other),
    }
    match other.restart_session(id.clone(), None).await.unwrap() {
        kallichore_api::RestartSessionResponse::RestartFailed(e) => {
            assert_eq!(e.error.code, "invalid_state")
        }
        other => panic!("restart from a second server: {:?}", other),
    }
    assert!(session_dir(&store, &id).join("lock").exists());
    assert_eq!(execute(&client, &id, "print(a)").await.trim(), "1");
}

#[tokio::test]
async fn test_suspend_while_restoring() {
    let Some(python) = python().await else { return };
    let (_tmp, store) = store_dir();
    let server = server(&store, &[]).await;
    let client = server.create_client().await;
    let id = start_test_kernel(&client, &python, &[]).await;
    execute(&client, &id, "a = 1\nb = 2").await;
    suspend(&client, &id).await;
    resume(&client, &id, None).await;

    // `a` loads; `b` is still pending when the session is suspended again
    execute(&client, &id, "a += 10").await;
    suspend(&client, &id).await;
    let record: serde_json::Value = serde_json::from_slice(
        &std::fs::read(session_dir(&store, &id).join("session.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(record["kernel_dir"], "kernel-2");
    assert!(!session_dir(&store, &id).join("kernel-1").exists());

    let mut req = ResumeSession::new();
    req.background = Some(true);
    resume(&client, &id, Some(req)).await;
    wait_for(&client, &id, "restore complete", |s| s.restore.is_none()).await;
    assert_eq!(execute(&client, &id, "print(a + b)").await.trim(), "13");
}
