#![allow(
    missing_docs,
    trivial_casts,
    unused_variables,
    unused_mut,
    unused_imports,
    unused_extern_crates,
    unused_attributes,
    non_camel_case_types
)]
#![allow(clippy::derive_partial_eq_without_eq, clippy::disallowed_names)]

use crate::server::Authorization;
use async_trait::async_trait;
use futures::Stream;
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::error::Error;
use std::task::{Context, Poll};
use swagger::{ApiError, ContextWrapper};

type ServiceError = Box<dyn Error + Send + Sync + 'static>;

pub const BASE_PATH: &str = "";
pub const API_VERSION: &str = "1.0.0";

mod auth;
pub use auth::{AuthenticationApi, Claims};

#[derive(Debug, PartialEq, Serialize, Deserialize)]
pub enum ClientHeartbeatResponse {
    /// Heartbeat received
    HeartbeatReceived(serde_json::Value),
}

#[derive(Debug, PartialEq, Serialize, Deserialize)]
#[must_use]
pub enum GetServerConfigurationResponse {
    /// The current server configuration
    TheCurrentServerConfiguration(models::ServerConfiguration),
    /// Failed to get configuration
    FailedToGetConfiguration(models::Error),
}

#[derive(Debug, PartialEq, Serialize, Deserialize)]
#[must_use]
pub enum GetSuspendStoreResponse {
    /// The suspend store
    TheSuspendStore(models::SuspendStore),
    /// Suspend is not enabled
    SuspendIsNotEnabled(models::Error),
    /// Unauthorized
    Unauthorized,
}

#[derive(Debug, PartialEq, Serialize, Deserialize)]
pub enum ListSessionsResponse {
    /// List of active sessions
    ListOfActiveSessions(models::SessionList),
}

#[derive(Debug, PartialEq, Serialize, Deserialize)]
#[must_use]
pub enum NewSessionResponse {
    /// The session ID
    TheSessionID(models::NewSession200Response),
    /// Invalid request
    InvalidRequest(models::Error),
    /// Unauthorized
    Unauthorized,
}

#[derive(Debug, PartialEq, Serialize, Deserialize)]
#[must_use]
pub enum RegisterMcpWorkspaceResponse {
    /// Workspace registered
    WorkspaceRegistered(models::McpWorkspace),
    /// Invalid request
    InvalidRequest(models::Error),
    /// Unauthorized
    Unauthorized,
}

#[derive(Debug, PartialEq, Serialize, Deserialize)]
#[must_use]
pub enum ServerStatusResponse {
    /// Server status and information
    ServerStatusAndInformation(models::ServerStatus),
    /// Error
    Error(models::Error),
}

#[derive(Debug, PartialEq, Serialize, Deserialize)]
#[must_use]
pub enum SetServerConfigurationResponse {
    /// Configuration updated
    ConfigurationUpdated(serde_json::Value),
    /// Error
    Error(models::Error),
    /// Unauthorized
    Unauthorized,
}

#[derive(Debug, PartialEq, Serialize, Deserialize)]
#[must_use]
pub enum ShutdownServerResponse {
    /// Shutting down
    ShuttingDown(serde_json::Value),
    /// Shutdown failed
    ShutdownFailed(models::Error),
    /// Unauthorized
    Unauthorized,
}

#[derive(Debug, PartialEq, Serialize, Deserialize)]
#[must_use]
pub enum SuspendAllResponse {
    /// Results
    Results(models::SuspendAllResult),
    /// Refused (strict mode)
    Refused(models::SuspendAllResult),
    /// Invalid request
    InvalidRequest(models::Error),
    /// Unauthorized
    Unauthorized,
}

#[derive(Debug, PartialEq, Serialize, Deserialize)]
#[must_use]
pub enum AdoptSessionResponse {
    /// Adopted
    Adopted(serde_json::Value),
    /// Adoption failed
    AdoptionFailed(models::Error),
    /// Session not found
    SessionNotFound,
    /// Unauthorized
    Unauthorized,
}

#[derive(Debug, PartialEq, Serialize, Deserialize)]
#[must_use]
pub enum CancelSuspendResponse {
    /// Cancel requested
    CancelRequested(serde_json::Value),
    /// Invalid request
    InvalidRequest(models::Error),
    /// Session not found
    SessionNotFound,
    /// Unauthorized
    Unauthorized,
}

#[derive(Debug, PartialEq, Serialize, Deserialize)]
#[must_use]
pub enum ChannelsUpgradeResponse {
    /// Upgraded connection
    UpgradedConnection(String),
    /// Invalid request
    InvalidRequest(models::Error),
    /// Unauthorized
    Unauthorized,
    /// Session not found
    SessionNotFound,
}

#[derive(Debug, PartialEq, Serialize, Deserialize)]
#[must_use]
pub enum ConnectionInfoResponse {
    /// Connection Info
    ConnectionInfo(models::ConnectionInfo),
    /// Failed
    Failed(models::Error),
    /// Unauthorized
    Unauthorized,
    /// Session not found
    SessionNotFound,
}

#[derive(Debug, PartialEq, Serialize, Deserialize)]
#[must_use]
pub enum DeleteSessionResponse {
    /// Session deleted
    SessionDeleted(serde_json::Value),
    /// Failed to delete session
    FailedToDeleteSession(models::Error),
    /// Unauthorized
    Unauthorized,
    /// Session not found
    SessionNotFound,
}

#[derive(Debug, PartialEq, Serialize, Deserialize)]
#[must_use]
pub enum DeregisterMcpWorkspaceResponse {
    /// Workspace deregistered
    WorkspaceDeregistered,
    /// Unauthorized
    Unauthorized,
    /// Workspace not found
    WorkspaceNotFound,
}

#[derive(Debug, PartialEq, Serialize, Deserialize)]
#[must_use]
pub enum ExecuteCodeResponse {
    /// Execution completed
    ExecutionCompleted(models::ExecuteReply),
    /// Invalid request
    InvalidRequest(models::Error),
    /// Unauthorized
    Unauthorized,
    /// Session not found
    SessionNotFound,
    /// Execution timed out
    ExecutionTimedOut(models::Error),
}

#[derive(Debug, PartialEq, Serialize, Deserialize)]
#[must_use]
pub enum GetSessionResponse {
    /// Session details
    SessionDetails(models::ActiveSession),
    /// Failed to get session
    FailedToGetSession(models::Error),
    /// Session not found
    SessionNotFound,
}

#[derive(Debug, PartialEq, Serialize, Deserialize)]
#[must_use]
pub enum GetSessionHistoryResponse {
    /// Execution history
    ExecutionHistory(Vec<models::ExecutionHistoryEntry>),
    /// Unauthorized
    Unauthorized,
    /// Session not found
    SessionNotFound,
}

#[derive(Debug, PartialEq, Serialize, Deserialize)]
#[must_use]
pub enum GetSuspendedVariablesResponse {
    /// Saved variables
    SavedVariables(serde_json::Value),
    /// Invalid request
    InvalidRequest(models::Error),
    /// Session not found
    SessionNotFound,
    /// Unauthorized
    Unauthorized,
}

#[derive(Debug, PartialEq, Serialize, Deserialize)]
#[must_use]
pub enum InterruptSessionResponse {
    /// Interrupted
    Interrupted(serde_json::Value),
    /// Interrupt failed
    InterruptFailed(models::Error),
    /// Unauthorized
    Unauthorized,
    /// Session not found
    SessionNotFound,
}

#[derive(Debug, PartialEq, Serialize, Deserialize)]
#[must_use]
pub enum KillSessionResponse {
    /// Killed
    Killed(serde_json::Value),
    /// Kill failed
    KillFailed(models::Error),
    /// Unauthorized
    Unauthorized,
    /// Session not found
    SessionNotFound,
}

#[derive(Debug, PartialEq, Serialize, Deserialize)]
#[must_use]
pub enum McpWorkspaceChannelResponse {
    /// Upgraded connection
    UpgradedConnection,
    /// Invalid request
    InvalidRequest(models::Error),
    /// Unauthorized
    Unauthorized,
    /// Workspace not found
    WorkspaceNotFound,
}

#[derive(Debug, PartialEq, Serialize, Deserialize)]
#[must_use]
pub enum ReassignSessionResponse {
    /// Reassigned
    Reassigned(models::ActiveSession),
    /// Invalid request (suspend_disabled, invalid_state)
    InvalidRequest(models::Error),
    /// Session not found
    SessionNotFound,
    /// Unauthorized
    Unauthorized,
}

#[derive(Debug, PartialEq, Serialize, Deserialize)]
#[must_use]
pub enum RestartSessionResponse {
    /// Restarted
    Restarted(serde_json::Value),
    /// Restart failed
    RestartFailed(models::StartupError),
    /// Unauthorized
    Unauthorized,
    /// Session not found
    SessionNotFound,
}

#[derive(Debug, PartialEq, Serialize, Deserialize)]
#[must_use]
pub enum RestoreSessionResponse {
    /// Done
    Done(serde_json::Value),
    /// Invalid request
    InvalidRequest(models::Error),
    /// Session not found
    SessionNotFound,
    /// Unauthorized
    Unauthorized,
}

#[derive(Debug, PartialEq, Serialize, Deserialize)]
#[must_use]
pub enum ResumeSessionResponse {
    /// Resumed
    Resumed(models::ResumeResult),
    /// Resume failed
    ResumeFailed(models::StartupError),
    /// Invalid request
    InvalidRequest(models::Error),
    /// Session not found
    SessionNotFound,
    /// Unauthorized
    Unauthorized,
}

#[derive(Debug, PartialEq, Serialize, Deserialize)]
#[must_use]
pub enum StartSessionResponse {
    /// Started
    Started(serde_json::Value),
    /// Start failed
    StartFailed(models::StartupError),
    /// Session not found
    SessionNotFound,
    /// Unauthorized
    Unauthorized,
}

#[derive(Debug, PartialEq, Serialize, Deserialize)]
#[must_use]
pub enum SuspendSessionResponse {
    /// Dry run result
    DryRunResult(models::SuspendCheck),
    /// Suspend started
    SuspendStarted(serde_json::Value),
    /// The session cannot be suspended
    TheSessionCannotBeSuspended(models::SuspendCheck),
    /// Invalid request
    InvalidRequest(models::Error),
    /// Session not found
    SessionNotFound,
    /// Unauthorized
    Unauthorized,
}

#[derive(Debug, PartialEq, Serialize, Deserialize)]
#[must_use]
pub enum UpdateClientMetadataResponse {
    /// Updated
    Updated(models::ActiveSession),
    /// Invalid request (invalid_state: another server is using the stored record)
    InvalidRequest(models::Error),
    /// Session not found
    SessionNotFound,
    /// Unauthorized
    Unauthorized,
}

/// API
#[async_trait]
#[allow(clippy::too_many_arguments, clippy::ptr_arg)]
pub trait Api<C: Send + Sync> {
    /// Notify the server that a client is connected
    async fn client_heartbeat(
        &self,
        client_heartbeat: models::ClientHeartbeat,
        context: &C,
    ) -> Result<ClientHeartbeatResponse, ApiError>;

    /// Get the server configuration
    async fn get_server_configuration(
        &self,
        context: &C,
    ) -> Result<GetServerConfigurationResponse, ApiError>;

    /// Get the state of the suspend store
    async fn get_suspend_store(&self, context: &C) -> Result<GetSuspendStoreResponse, ApiError>;

    /// List active sessions
    async fn list_sessions(&self, context: &C) -> Result<ListSessionsResponse, ApiError>;

    /// Create a new session
    async fn new_session(
        &self,
        new_session: models::NewSession,
        context: &C,
    ) -> Result<NewSessionResponse, ApiError>;

    /// Register a Positron workspace with the MCP server
    async fn register_mcp_workspace(
        &self,
        mcp_workspace_registration: models::McpWorkspaceRegistration,
        context: &C,
    ) -> Result<RegisterMcpWorkspaceResponse, ApiError>;

    /// Get server status and information
    async fn server_status(&self, context: &C) -> Result<ServerStatusResponse, ApiError>;

    /// Change the server configuration
    async fn set_server_configuration(
        &self,
        server_configuration: models::ServerConfiguration,
        context: &C,
    ) -> Result<SetServerConfigurationResponse, ApiError>;

    /// Shut down all sessions and the server itself
    async fn shutdown_server(
        &self,
        shutdown_server: Option<models::ShutdownServer>,
        context: &C,
    ) -> Result<ShutdownServerResponse, ApiError>;

    /// Suspend several sessions
    async fn suspend_all(
        &self,
        suspend_all: models::SuspendAll,
        context: &C,
    ) -> Result<SuspendAllResponse, ApiError>;

    /// Adopt an existing session
    async fn adopt_session(
        &self,
        session_id: String,
        connection_info: models::ConnectionInfo,
        context: &C,
    ) -> Result<AdoptSessionResponse, ApiError>;

    /// Cancel a suspend in progress
    async fn cancel_suspend(
        &self,
        session_id: String,
        context: &C,
    ) -> Result<CancelSuspendResponse, ApiError>;

    /// Upgrade to a WebSocket or domain socket for channel communication
    async fn channels_upgrade(
        &self,
        session_id: String,
        context: &C,
    ) -> Result<ChannelsUpgradeResponse, ApiError>;

    /// Get Jupyter connection information for the session
    async fn connection_info(
        &self,
        session_id: String,
        context: &C,
    ) -> Result<ConnectionInfoResponse, ApiError>;

    /// Delete session
    async fn delete_session(
        &self,
        session_id: String,
        context: &C,
    ) -> Result<DeleteSessionResponse, ApiError>;

    /// Deregister a Positron workspace
    async fn deregister_mcp_workspace(
        &self,
        workspace_id: String,
        context: &C,
    ) -> Result<DeregisterMcpWorkspaceResponse, ApiError>;

    /// Execute code and return results
    async fn execute_code(
        &self,
        session_id: String,
        execute_request: models::ExecuteRequest,
        context: &C,
    ) -> Result<ExecuteCodeResponse, ApiError>;

    /// Get session details
    async fn get_session(
        &self,
        session_id: String,
        context: &C,
    ) -> Result<GetSessionResponse, ApiError>;

    /// Get the session's execution history
    async fn get_session_history(
        &self,
        session_id: String,
        context: &C,
    ) -> Result<GetSessionHistoryResponse, ApiError>;

    /// Get the variables a suspended session saved
    async fn get_suspended_variables(
        &self,
        session_id: String,
        context: &C,
    ) -> Result<GetSuspendedVariablesResponse, ApiError>;

    /// Interrupt session
    async fn interrupt_session(
        &self,
        session_id: String,
        context: &C,
    ) -> Result<InterruptSessionResponse, ApiError>;

    /// Force quit session
    async fn kill_session(
        &self,
        session_id: String,
        context: &C,
    ) -> Result<KillSessionResponse, ApiError>;

    /// Upgrade to a WebSocket carrying the MCP frontend channel
    async fn mcp_workspace_channel(
        &self,
        workspace_id: String,
        context: &C,
    ) -> Result<McpWorkspaceChannelResponse, ApiError>;

    /// Give a suspended session to another workspace
    async fn reassign_session(
        &self,
        session_id: String,
        reassign_session: models::ReassignSession,
        context: &C,
    ) -> Result<ReassignSessionResponse, ApiError>;

    /// Restart a session
    async fn restart_session(
        &self,
        session_id: String,
        restart_session: Option<models::RestartSession>,
        context: &C,
    ) -> Result<RestartSessionResponse, ApiError>;

    /// Control the restore of a resumed session
    async fn restore_session(
        &self,
        session_id: String,
        restore_action: models::RestoreAction,
        context: &C,
    ) -> Result<RestoreSessionResponse, ApiError>;

    /// Resume a suspended session
    async fn resume_session(
        &self,
        session_id: String,
        resume_session: Option<models::ResumeSession>,
        context: &C,
    ) -> Result<ResumeSessionResponse, ApiError>;

    /// Start a session
    async fn start_session(
        &self,
        session_id: String,
        context: &C,
    ) -> Result<StartSessionResponse, ApiError>;

    /// Suspend a session
    async fn suspend_session(
        &self,
        session_id: String,
        suspend_session: models::SuspendSession,
        context: &C,
    ) -> Result<SuspendSessionResponse, ApiError>;

    /// Replace a session's client metadata
    async fn update_client_metadata(
        &self,
        session_id: String,
        update_client_metadata: models::UpdateClientMetadata,
        context: &C,
    ) -> Result<UpdateClientMetadataResponse, ApiError>;
}

/// API where `Context` isn't passed on every API call
#[async_trait]
#[allow(clippy::too_many_arguments, clippy::ptr_arg)]
pub trait ApiNoContext<C: Send + Sync> {
    fn context(&self) -> &C;

    /// Notify the server that a client is connected
    async fn client_heartbeat(
        &self,
        client_heartbeat: models::ClientHeartbeat,
    ) -> Result<ClientHeartbeatResponse, ApiError>;

    /// Get the server configuration
    async fn get_server_configuration(&self) -> Result<GetServerConfigurationResponse, ApiError>;

    /// Get the state of the suspend store
    async fn get_suspend_store(&self) -> Result<GetSuspendStoreResponse, ApiError>;

    /// List active sessions
    async fn list_sessions(&self) -> Result<ListSessionsResponse, ApiError>;

    /// Create a new session
    async fn new_session(
        &self,
        new_session: models::NewSession,
    ) -> Result<NewSessionResponse, ApiError>;

    /// Register a Positron workspace with the MCP server
    async fn register_mcp_workspace(
        &self,
        mcp_workspace_registration: models::McpWorkspaceRegistration,
    ) -> Result<RegisterMcpWorkspaceResponse, ApiError>;

    /// Get server status and information
    async fn server_status(&self) -> Result<ServerStatusResponse, ApiError>;

    /// Change the server configuration
    async fn set_server_configuration(
        &self,
        server_configuration: models::ServerConfiguration,
    ) -> Result<SetServerConfigurationResponse, ApiError>;

    /// Shut down all sessions and the server itself
    async fn shutdown_server(
        &self,
        shutdown_server: Option<models::ShutdownServer>,
    ) -> Result<ShutdownServerResponse, ApiError>;

    /// Suspend several sessions
    async fn suspend_all(
        &self,
        suspend_all: models::SuspendAll,
    ) -> Result<SuspendAllResponse, ApiError>;

    /// Adopt an existing session
    async fn adopt_session(
        &self,
        session_id: String,
        connection_info: models::ConnectionInfo,
    ) -> Result<AdoptSessionResponse, ApiError>;

    /// Cancel a suspend in progress
    async fn cancel_suspend(&self, session_id: String) -> Result<CancelSuspendResponse, ApiError>;

    /// Upgrade to a WebSocket or domain socket for channel communication
    async fn channels_upgrade(
        &self,
        session_id: String,
    ) -> Result<ChannelsUpgradeResponse, ApiError>;

    /// Get Jupyter connection information for the session
    async fn connection_info(&self, session_id: String)
        -> Result<ConnectionInfoResponse, ApiError>;

    /// Delete session
    async fn delete_session(&self, session_id: String) -> Result<DeleteSessionResponse, ApiError>;

    /// Deregister a Positron workspace
    async fn deregister_mcp_workspace(
        &self,
        workspace_id: String,
    ) -> Result<DeregisterMcpWorkspaceResponse, ApiError>;

    /// Execute code and return results
    async fn execute_code(
        &self,
        session_id: String,
        execute_request: models::ExecuteRequest,
    ) -> Result<ExecuteCodeResponse, ApiError>;

    /// Get session details
    async fn get_session(&self, session_id: String) -> Result<GetSessionResponse, ApiError>;

    /// Get the session's execution history
    async fn get_session_history(
        &self,
        session_id: String,
    ) -> Result<GetSessionHistoryResponse, ApiError>;

    /// Get the variables a suspended session saved
    async fn get_suspended_variables(
        &self,
        session_id: String,
    ) -> Result<GetSuspendedVariablesResponse, ApiError>;

    /// Interrupt session
    async fn interrupt_session(
        &self,
        session_id: String,
    ) -> Result<InterruptSessionResponse, ApiError>;

    /// Force quit session
    async fn kill_session(&self, session_id: String) -> Result<KillSessionResponse, ApiError>;

    /// Upgrade to a WebSocket carrying the MCP frontend channel
    async fn mcp_workspace_channel(
        &self,
        workspace_id: String,
    ) -> Result<McpWorkspaceChannelResponse, ApiError>;

    /// Give a suspended session to another workspace
    async fn reassign_session(
        &self,
        session_id: String,
        reassign_session: models::ReassignSession,
    ) -> Result<ReassignSessionResponse, ApiError>;

    /// Restart a session
    async fn restart_session(
        &self,
        session_id: String,
        restart_session: Option<models::RestartSession>,
    ) -> Result<RestartSessionResponse, ApiError>;

    /// Control the restore of a resumed session
    async fn restore_session(
        &self,
        session_id: String,
        restore_action: models::RestoreAction,
    ) -> Result<RestoreSessionResponse, ApiError>;

    /// Resume a suspended session
    async fn resume_session(
        &self,
        session_id: String,
        resume_session: Option<models::ResumeSession>,
    ) -> Result<ResumeSessionResponse, ApiError>;

    /// Start a session
    async fn start_session(&self, session_id: String) -> Result<StartSessionResponse, ApiError>;

    /// Suspend a session
    async fn suspend_session(
        &self,
        session_id: String,
        suspend_session: models::SuspendSession,
    ) -> Result<SuspendSessionResponse, ApiError>;

    /// Replace a session's client metadata
    async fn update_client_metadata(
        &self,
        session_id: String,
        update_client_metadata: models::UpdateClientMetadata,
    ) -> Result<UpdateClientMetadataResponse, ApiError>;
}

/// Trait to extend an API to make it easy to bind it to a context.
pub trait ContextWrapperExt<C: Send + Sync>
where
    Self: Sized,
{
    /// Binds this API to a context.
    fn with_context(self, context: C) -> ContextWrapper<Self, C>;
}

impl<T: Api<C> + Send + Sync, C: Clone + Send + Sync> ContextWrapperExt<C> for T {
    fn with_context(self: T, context: C) -> ContextWrapper<T, C> {
        ContextWrapper::<T, C>::new(self, context)
    }
}

#[async_trait]
impl<T: Api<C> + Send + Sync, C: Clone + Send + Sync> ApiNoContext<C> for ContextWrapper<T, C> {
    fn context(&self) -> &C {
        ContextWrapper::context(self)
    }

    /// Notify the server that a client is connected
    async fn client_heartbeat(
        &self,
        client_heartbeat: models::ClientHeartbeat,
    ) -> Result<ClientHeartbeatResponse, ApiError> {
        let context = self.context().clone();
        self.api()
            .client_heartbeat(client_heartbeat, &context)
            .await
    }

    /// Get the server configuration
    async fn get_server_configuration(&self) -> Result<GetServerConfigurationResponse, ApiError> {
        let context = self.context().clone();
        self.api().get_server_configuration(&context).await
    }

    /// Get the state of the suspend store
    async fn get_suspend_store(&self) -> Result<GetSuspendStoreResponse, ApiError> {
        let context = self.context().clone();
        self.api().get_suspend_store(&context).await
    }

    /// List active sessions
    async fn list_sessions(&self) -> Result<ListSessionsResponse, ApiError> {
        let context = self.context().clone();
        self.api().list_sessions(&context).await
    }

    /// Create a new session
    async fn new_session(
        &self,
        new_session: models::NewSession,
    ) -> Result<NewSessionResponse, ApiError> {
        let context = self.context().clone();
        self.api().new_session(new_session, &context).await
    }

    /// Register a Positron workspace with the MCP server
    async fn register_mcp_workspace(
        &self,
        mcp_workspace_registration: models::McpWorkspaceRegistration,
    ) -> Result<RegisterMcpWorkspaceResponse, ApiError> {
        let context = self.context().clone();
        self.api()
            .register_mcp_workspace(mcp_workspace_registration, &context)
            .await
    }

    /// Get server status and information
    async fn server_status(&self) -> Result<ServerStatusResponse, ApiError> {
        let context = self.context().clone();
        self.api().server_status(&context).await
    }

    /// Change the server configuration
    async fn set_server_configuration(
        &self,
        server_configuration: models::ServerConfiguration,
    ) -> Result<SetServerConfigurationResponse, ApiError> {
        let context = self.context().clone();
        self.api()
            .set_server_configuration(server_configuration, &context)
            .await
    }

    /// Shut down all sessions and the server itself
    async fn shutdown_server(
        &self,
        shutdown_server: Option<models::ShutdownServer>,
    ) -> Result<ShutdownServerResponse, ApiError> {
        let context = self.context().clone();
        self.api().shutdown_server(shutdown_server, &context).await
    }

    /// Suspend several sessions
    async fn suspend_all(
        &self,
        suspend_all: models::SuspendAll,
    ) -> Result<SuspendAllResponse, ApiError> {
        let context = self.context().clone();
        self.api().suspend_all(suspend_all, &context).await
    }

    /// Adopt an existing session
    async fn adopt_session(
        &self,
        session_id: String,
        connection_info: models::ConnectionInfo,
    ) -> Result<AdoptSessionResponse, ApiError> {
        let context = self.context().clone();
        self.api()
            .adopt_session(session_id, connection_info, &context)
            .await
    }

    /// Cancel a suspend in progress
    async fn cancel_suspend(&self, session_id: String) -> Result<CancelSuspendResponse, ApiError> {
        let context = self.context().clone();
        self.api().cancel_suspend(session_id, &context).await
    }

    /// Upgrade to a WebSocket or domain socket for channel communication
    async fn channels_upgrade(
        &self,
        session_id: String,
    ) -> Result<ChannelsUpgradeResponse, ApiError> {
        let context = self.context().clone();
        self.api().channels_upgrade(session_id, &context).await
    }

    /// Get Jupyter connection information for the session
    async fn connection_info(
        &self,
        session_id: String,
    ) -> Result<ConnectionInfoResponse, ApiError> {
        let context = self.context().clone();
        self.api().connection_info(session_id, &context).await
    }

    /// Delete session
    async fn delete_session(&self, session_id: String) -> Result<DeleteSessionResponse, ApiError> {
        let context = self.context().clone();
        self.api().delete_session(session_id, &context).await
    }

    /// Deregister a Positron workspace
    async fn deregister_mcp_workspace(
        &self,
        workspace_id: String,
    ) -> Result<DeregisterMcpWorkspaceResponse, ApiError> {
        let context = self.context().clone();
        self.api()
            .deregister_mcp_workspace(workspace_id, &context)
            .await
    }

    /// Execute code and return results
    async fn execute_code(
        &self,
        session_id: String,
        execute_request: models::ExecuteRequest,
    ) -> Result<ExecuteCodeResponse, ApiError> {
        let context = self.context().clone();
        self.api()
            .execute_code(session_id, execute_request, &context)
            .await
    }

    /// Get session details
    async fn get_session(&self, session_id: String) -> Result<GetSessionResponse, ApiError> {
        let context = self.context().clone();
        self.api().get_session(session_id, &context).await
    }

    /// Get the session's execution history
    async fn get_session_history(
        &self,
        session_id: String,
    ) -> Result<GetSessionHistoryResponse, ApiError> {
        let context = self.context().clone();
        self.api().get_session_history(session_id, &context).await
    }

    /// Get the variables a suspended session saved
    async fn get_suspended_variables(
        &self,
        session_id: String,
    ) -> Result<GetSuspendedVariablesResponse, ApiError> {
        let context = self.context().clone();
        self.api()
            .get_suspended_variables(session_id, &context)
            .await
    }

    /// Interrupt session
    async fn interrupt_session(
        &self,
        session_id: String,
    ) -> Result<InterruptSessionResponse, ApiError> {
        let context = self.context().clone();
        self.api().interrupt_session(session_id, &context).await
    }

    /// Force quit session
    async fn kill_session(&self, session_id: String) -> Result<KillSessionResponse, ApiError> {
        let context = self.context().clone();
        self.api().kill_session(session_id, &context).await
    }

    /// Upgrade to a WebSocket carrying the MCP frontend channel
    async fn mcp_workspace_channel(
        &self,
        workspace_id: String,
    ) -> Result<McpWorkspaceChannelResponse, ApiError> {
        let context = self.context().clone();
        self.api()
            .mcp_workspace_channel(workspace_id, &context)
            .await
    }

    /// Give a suspended session to another workspace
    async fn reassign_session(
        &self,
        session_id: String,
        reassign_session: models::ReassignSession,
    ) -> Result<ReassignSessionResponse, ApiError> {
        let context = self.context().clone();
        self.api()
            .reassign_session(session_id, reassign_session, &context)
            .await
    }

    /// Restart a session
    async fn restart_session(
        &self,
        session_id: String,
        restart_session: Option<models::RestartSession>,
    ) -> Result<RestartSessionResponse, ApiError> {
        let context = self.context().clone();
        self.api()
            .restart_session(session_id, restart_session, &context)
            .await
    }

    /// Control the restore of a resumed session
    async fn restore_session(
        &self,
        session_id: String,
        restore_action: models::RestoreAction,
    ) -> Result<RestoreSessionResponse, ApiError> {
        let context = self.context().clone();
        self.api()
            .restore_session(session_id, restore_action, &context)
            .await
    }

    /// Resume a suspended session
    async fn resume_session(
        &self,
        session_id: String,
        resume_session: Option<models::ResumeSession>,
    ) -> Result<ResumeSessionResponse, ApiError> {
        let context = self.context().clone();
        self.api()
            .resume_session(session_id, resume_session, &context)
            .await
    }

    /// Start a session
    async fn start_session(&self, session_id: String) -> Result<StartSessionResponse, ApiError> {
        let context = self.context().clone();
        self.api().start_session(session_id, &context).await
    }

    /// Suspend a session
    async fn suspend_session(
        &self,
        session_id: String,
        suspend_session: models::SuspendSession,
    ) -> Result<SuspendSessionResponse, ApiError> {
        let context = self.context().clone();
        self.api()
            .suspend_session(session_id, suspend_session, &context)
            .await
    }

    /// Replace a session's client metadata
    async fn update_client_metadata(
        &self,
        session_id: String,
        update_client_metadata: models::UpdateClientMetadata,
    ) -> Result<UpdateClientMetadataResponse, ApiError> {
        let context = self.context().clone();
        self.api()
            .update_client_metadata(session_id, update_client_metadata, &context)
            .await
    }
}

#[cfg(feature = "client")]
pub mod client;

// Re-export Client as a top-level name
#[cfg(feature = "client")]
pub use client::Client;

#[cfg(feature = "server")]
pub mod server;

// Re-export router() as a top-level name
#[cfg(feature = "server")]
pub use self::server::Service;

#[cfg(feature = "server")]
pub mod context;

pub mod models;

#[cfg(any(feature = "client", feature = "server"))]
pub(crate) mod header;
