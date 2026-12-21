//! Main library entry point for kallichore_api implementation.

#![allow(unused_imports)]

use async_trait::async_trait;
use futures::{future, Stream, StreamExt, TryFutureExt, TryStreamExt};
use hyper::server::conn::http1;
use hyper::service::{service_fn, Service};
use hyper_util::rt::TokioIo;
use log::info;
use std::future::Future;
use std::marker::PhantomData;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};
use swagger::auth::MakeAllowAllAuthenticator;
use swagger::EmptyContext;
use swagger::{Has, XSpanIdString};
use tokio::net::TcpListener;

use kallichore_api::models;

/// Creates an HTTP server (HTTPS/TLS support removed)
pub async fn create(addr: &str, #[allow(unused_variables)] https: bool) {
    let addr: SocketAddr = addr.parse().expect("Failed to parse bind address");
    let listener = TcpListener::bind(&addr).await.unwrap();

    let server = Server::new();

    let service = MakeService::new(server);
    let service = MakeAllowAllAuthenticator::new(service, "cosmo");

    #[allow(unused_mut)]
    let mut service =
        kallichore_api::server::context::MakeAddContext::<_, EmptyContext>::new(service);

    info!("Starting a server (over http, so no TLS)");
    println!("Listening on http://{}", addr);

    loop {
        // When an incoming TCP connection is received grab a TCP stream for
        // client<->server communication.
        //
        // Note, this is a .await point, this loop will loop forever but is not a busy loop. The
        // .await point allows the Tokio runtime to pull the task off of the thread until the task
        // has work to do. In this case, a connection arrives on the port we are listening on and
        // the task is woken up, at which point the task is then put back on a thread, and is
        // driven forward by the runtime, eventually yielding a TCP stream.
        let (tcp_stream, addr) = listener
            .accept()
            .await
            .expect("Failed to accept connection");

        let service = service.call(addr).await.unwrap();
        let io = TokioIo::new(tcp_stream);
        // Spin up a new task in Tokio so we can continue to listen for new TCP connection on the
        // current task without waiting for the processing of the HTTP1 connection we just received
        // to finish
        tokio::task::spawn(async move {
            // Handle the connection from the client using HTTP1 and pass any
            // HTTP requests received on that connection to the `hello` function
            let result = http1::Builder::new().serve_connection(io, service).await;
            if let Err(err) = result {
                println!("Error serving connection: {err:?}");
            }
        });
    }
}

#[derive(Copy)]
pub struct Server<C> {
    marker: PhantomData<C>,
}

impl<C> Server<C> {
    pub fn new() -> Self {
        Server {
            marker: PhantomData,
        }
    }
}

impl<C> Clone for Server<C> {
    fn clone(&self) -> Self {
        Self {
            marker: PhantomData,
        }
    }
}

use crate::server_auth;
use jsonwebtoken::{
    decode, encode, errors::Error as JwtError, Algorithm, DecodingKey, EncodingKey, Header,
    TokenData, Validation,
};
use serde::{Deserialize, Serialize};
use swagger::auth::Authorization;

use kallichore_api::server::MakeService;
use kallichore_api::{
    AdoptSessionResponse, Api, CancelSuspendResponse, ChannelsUpgradeResponse,
    ClientHeartbeatResponse, ConnectionInfoResponse, DeleteSessionResponse,
    DeregisterMcpWorkspaceResponse, ExecuteCodeResponse, GetServerConfigurationResponse,
    GetSessionHistoryResponse, GetSessionResponse, GetSuspendStoreResponse,
    GetSuspendedVariablesResponse, InterruptSessionResponse, KillSessionResponse,
    ListSessionsResponse, McpWorkspaceChannelResponse, NewSessionResponse, ReassignSessionResponse,
    RegisterMcpWorkspaceResponse, RestartSessionResponse, RestoreSessionResponse,
    ResumeSessionResponse, ServerStatusResponse, SetServerConfigurationResponse,
    ShutdownServerResponse, StartSessionResponse, SuspendAllResponse, SuspendSessionResponse,
    UpdateClientMetadataResponse,
};
use std::error::Error;
use swagger::ApiError;

#[async_trait]
impl<C> Api<C> for Server<C>
where
    C: Has<XSpanIdString> + Send + Sync,
{
    /// Notify the server that a client is connected
    async fn client_heartbeat(
        &self,
        client_heartbeat: models::ClientHeartbeat,
        context: &C,
    ) -> Result<ClientHeartbeatResponse, ApiError> {
        info!(
            "client_heartbeat({:?}) - X-Span-ID: {:?}",
            client_heartbeat,
            context.get().0.clone()
        );
        Err(ApiError("Api-Error: Operation is NOT implemented".into()))
    }

    /// Get the server configuration
    async fn get_server_configuration(
        &self,
        context: &C,
    ) -> Result<GetServerConfigurationResponse, ApiError> {
        info!(
            "get_server_configuration() - X-Span-ID: {:?}",
            context.get().0.clone()
        );
        Err(ApiError("Api-Error: Operation is NOT implemented".into()))
    }

    /// Get the state of the suspend store
    async fn get_suspend_store(&self, context: &C) -> Result<GetSuspendStoreResponse, ApiError> {
        info!(
            "get_suspend_store() - X-Span-ID: {:?}",
            context.get().0.clone()
        );
        Err(ApiError("Api-Error: Operation is NOT implemented".into()))
    }

    /// List active sessions
    async fn list_sessions(&self, context: &C) -> Result<ListSessionsResponse, ApiError> {
        info!("list_sessions() - X-Span-ID: {:?}", context.get().0.clone());
        Err(ApiError("Api-Error: Operation is NOT implemented".into()))
    }

    /// Create a new session
    async fn new_session(
        &self,
        new_session: models::NewSession,
        context: &C,
    ) -> Result<NewSessionResponse, ApiError> {
        info!(
            "new_session({:?}) - X-Span-ID: {:?}",
            new_session,
            context.get().0.clone()
        );
        Err(ApiError("Api-Error: Operation is NOT implemented".into()))
    }

    /// Register a Positron workspace with the MCP server
    async fn register_mcp_workspace(
        &self,
        mcp_workspace_registration: models::McpWorkspaceRegistration,
        context: &C,
    ) -> Result<RegisterMcpWorkspaceResponse, ApiError> {
        info!(
            "register_mcp_workspace({:?}) - X-Span-ID: {:?}",
            mcp_workspace_registration,
            context.get().0.clone()
        );
        Err(ApiError("Api-Error: Operation is NOT implemented".into()))
    }

    /// Get server status and information
    async fn server_status(&self, context: &C) -> Result<ServerStatusResponse, ApiError> {
        info!("server_status() - X-Span-ID: {:?}", context.get().0.clone());
        Err(ApiError("Api-Error: Operation is NOT implemented".into()))
    }

    /// Change the server configuration
    async fn set_server_configuration(
        &self,
        server_configuration: models::ServerConfiguration,
        context: &C,
    ) -> Result<SetServerConfigurationResponse, ApiError> {
        info!(
            "set_server_configuration({:?}) - X-Span-ID: {:?}",
            server_configuration,
            context.get().0.clone()
        );
        Err(ApiError("Api-Error: Operation is NOT implemented".into()))
    }

    /// Shut down all sessions and the server itself
    async fn shutdown_server(
        &self,
        shutdown_server: Option<models::ShutdownServer>,
        context: &C,
    ) -> Result<ShutdownServerResponse, ApiError> {
        info!(
            "shutdown_server({:?}) - X-Span-ID: {:?}",
            shutdown_server,
            context.get().0.clone()
        );
        Err(ApiError("Api-Error: Operation is NOT implemented".into()))
    }

    /// Suspend several sessions
    async fn suspend_all(
        &self,
        suspend_all: models::SuspendAll,
        context: &C,
    ) -> Result<SuspendAllResponse, ApiError> {
        info!(
            "suspend_all({:?}) - X-Span-ID: {:?}",
            suspend_all,
            context.get().0.clone()
        );
        Err(ApiError("Api-Error: Operation is NOT implemented".into()))
    }

    /// Adopt an existing session
    async fn adopt_session(
        &self,
        session_id: String,
        connection_info: models::ConnectionInfo,
        context: &C,
    ) -> Result<AdoptSessionResponse, ApiError> {
        info!(
            "adopt_session(\"{}\", {:?}) - X-Span-ID: {:?}",
            session_id,
            connection_info,
            context.get().0.clone()
        );
        Err(ApiError("Api-Error: Operation is NOT implemented".into()))
    }

    /// Cancel a suspend in progress
    async fn cancel_suspend(
        &self,
        session_id: String,
        context: &C,
    ) -> Result<CancelSuspendResponse, ApiError> {
        info!(
            "cancel_suspend(\"{}\") - X-Span-ID: {:?}",
            session_id,
            context.get().0.clone()
        );
        Err(ApiError("Api-Error: Operation is NOT implemented".into()))
    }

    /// Upgrade to a WebSocket or domain socket for channel communication
    async fn channels_upgrade(
        &self,
        session_id: String,
        context: &C,
    ) -> Result<ChannelsUpgradeResponse, ApiError> {
        info!(
            "channels_upgrade(\"{}\") - X-Span-ID: {:?}",
            session_id,
            context.get().0.clone()
        );
        Err(ApiError("Api-Error: Operation is NOT implemented".into()))
    }

    /// Get Jupyter connection information for the session
    async fn connection_info(
        &self,
        session_id: String,
        context: &C,
    ) -> Result<ConnectionInfoResponse, ApiError> {
        info!(
            "connection_info(\"{}\") - X-Span-ID: {:?}",
            session_id,
            context.get().0.clone()
        );
        Err(ApiError("Api-Error: Operation is NOT implemented".into()))
    }

    /// Delete session
    async fn delete_session(
        &self,
        session_id: String,
        context: &C,
    ) -> Result<DeleteSessionResponse, ApiError> {
        info!(
            "delete_session(\"{}\") - X-Span-ID: {:?}",
            session_id,
            context.get().0.clone()
        );
        Err(ApiError("Api-Error: Operation is NOT implemented".into()))
    }

    /// Deregister a Positron workspace
    async fn deregister_mcp_workspace(
        &self,
        workspace_id: String,
        context: &C,
    ) -> Result<DeregisterMcpWorkspaceResponse, ApiError> {
        info!(
            "deregister_mcp_workspace(\"{}\") - X-Span-ID: {:?}",
            workspace_id,
            context.get().0.clone()
        );
        Err(ApiError("Api-Error: Operation is NOT implemented".into()))
    }

    /// Execute code and return results
    async fn execute_code(
        &self,
        session_id: String,
        execute_request: models::ExecuteRequest,
        context: &C,
    ) -> Result<ExecuteCodeResponse, ApiError> {
        info!(
            "execute_code(\"{}\", {:?}) - X-Span-ID: {:?}",
            session_id,
            execute_request,
            context.get().0.clone()
        );
        Err(ApiError("Api-Error: Operation is NOT implemented".into()))
    }

    /// Get session details
    async fn get_session(
        &self,
        session_id: String,
        context: &C,
    ) -> Result<GetSessionResponse, ApiError> {
        info!(
            "get_session(\"{}\") - X-Span-ID: {:?}",
            session_id,
            context.get().0.clone()
        );
        Err(ApiError("Api-Error: Operation is NOT implemented".into()))
    }

    /// Get the session's execution history
    async fn get_session_history(
        &self,
        session_id: String,
        context: &C,
    ) -> Result<GetSessionHistoryResponse, ApiError> {
        info!(
            "get_session_history(\"{}\") - X-Span-ID: {:?}",
            session_id,
            context.get().0.clone()
        );
        Err(ApiError("Api-Error: Operation is NOT implemented".into()))
    }

    /// Get the variables a suspended session saved
    async fn get_suspended_variables(
        &self,
        session_id: String,
        context: &C,
    ) -> Result<GetSuspendedVariablesResponse, ApiError> {
        info!(
            "get_suspended_variables(\"{}\") - X-Span-ID: {:?}",
            session_id,
            context.get().0.clone()
        );
        Err(ApiError("Api-Error: Operation is NOT implemented".into()))
    }

    /// Interrupt session
    async fn interrupt_session(
        &self,
        session_id: String,
        context: &C,
    ) -> Result<InterruptSessionResponse, ApiError> {
        info!(
            "interrupt_session(\"{}\") - X-Span-ID: {:?}",
            session_id,
            context.get().0.clone()
        );
        Err(ApiError("Api-Error: Operation is NOT implemented".into()))
    }

    /// Force quit session
    async fn kill_session(
        &self,
        session_id: String,
        context: &C,
    ) -> Result<KillSessionResponse, ApiError> {
        info!(
            "kill_session(\"{}\") - X-Span-ID: {:?}",
            session_id,
            context.get().0.clone()
        );
        Err(ApiError("Api-Error: Operation is NOT implemented".into()))
    }

    /// Upgrade to a WebSocket carrying the MCP frontend channel
    async fn mcp_workspace_channel(
        &self,
        workspace_id: String,
        context: &C,
    ) -> Result<McpWorkspaceChannelResponse, ApiError> {
        info!(
            "mcp_workspace_channel(\"{}\") - X-Span-ID: {:?}",
            workspace_id,
            context.get().0.clone()
        );
        Err(ApiError("Api-Error: Operation is NOT implemented".into()))
    }

    /// Give a suspended session to another workspace
    async fn reassign_session(
        &self,
        session_id: String,
        reassign_session: models::ReassignSession,
        context: &C,
    ) -> Result<ReassignSessionResponse, ApiError> {
        info!(
            "reassign_session(\"{}\", {:?}) - X-Span-ID: {:?}",
            session_id,
            reassign_session,
            context.get().0.clone()
        );
        Err(ApiError("Api-Error: Operation is NOT implemented".into()))
    }

    /// Restart a session
    async fn restart_session(
        &self,
        session_id: String,
        restart_session: Option<models::RestartSession>,
        context: &C,
    ) -> Result<RestartSessionResponse, ApiError> {
        info!(
            "restart_session(\"{}\", {:?}) - X-Span-ID: {:?}",
            session_id,
            restart_session,
            context.get().0.clone()
        );
        Err(ApiError("Api-Error: Operation is NOT implemented".into()))
    }

    /// Control the restore of a resumed session
    async fn restore_session(
        &self,
        session_id: String,
        restore_action: models::RestoreAction,
        context: &C,
    ) -> Result<RestoreSessionResponse, ApiError> {
        info!(
            "restore_session(\"{}\", {:?}) - X-Span-ID: {:?}",
            session_id,
            restore_action,
            context.get().0.clone()
        );
        Err(ApiError("Api-Error: Operation is NOT implemented".into()))
    }

    /// Resume a suspended session
    async fn resume_session(
        &self,
        session_id: String,
        resume_session: Option<models::ResumeSession>,
        context: &C,
    ) -> Result<ResumeSessionResponse, ApiError> {
        info!(
            "resume_session(\"{}\", {:?}) - X-Span-ID: {:?}",
            session_id,
            resume_session,
            context.get().0.clone()
        );
        Err(ApiError("Api-Error: Operation is NOT implemented".into()))
    }

    /// Start a session
    async fn start_session(
        &self,
        session_id: String,
        context: &C,
    ) -> Result<StartSessionResponse, ApiError> {
        info!(
            "start_session(\"{}\") - X-Span-ID: {:?}",
            session_id,
            context.get().0.clone()
        );
        Err(ApiError("Api-Error: Operation is NOT implemented".into()))
    }

    /// Suspend a session
    async fn suspend_session(
        &self,
        session_id: String,
        suspend_session: models::SuspendSession,
        context: &C,
    ) -> Result<SuspendSessionResponse, ApiError> {
        info!(
            "suspend_session(\"{}\", {:?}) - X-Span-ID: {:?}",
            session_id,
            suspend_session,
            context.get().0.clone()
        );
        Err(ApiError("Api-Error: Operation is NOT implemented".into()))
    }

    /// Replace a session's client metadata
    async fn update_client_metadata(
        &self,
        session_id: String,
        update_client_metadata: models::UpdateClientMetadata,
        context: &C,
    ) -> Result<UpdateClientMetadataResponse, ApiError> {
        info!(
            "update_client_metadata(\"{}\", {:?}) - X-Span-ID: {:?}",
            session_id,
            update_client_metadata,
            context.get().0.clone()
        );
        Err(ApiError("Api-Error: Operation is NOT implemented".into()))
    }
}
