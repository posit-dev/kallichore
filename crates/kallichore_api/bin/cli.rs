//! CLI tool driving the API client
use anyhow::{anyhow, Context, Result};
use clap::Parser;
use dialoguer::Confirm;
use log::{debug, info};
// models may be unused if all inputs are primitive types
#[allow(unused_imports)]
use kallichore_api::{
    models, AdoptSessionResponse, ApiNoContext, CancelSuspendResponse, ChannelsUpgradeResponse,
    Client, ClientHeartbeatResponse, ConnectionInfoResponse, ContextWrapperExt,
    DeleteSessionResponse, DeregisterMcpWorkspaceResponse, ExecuteCodeResponse,
    GetServerConfigurationResponse, GetSessionHistoryResponse, GetSessionResponse,
    GetSuspendStoreResponse, GetSuspendedVariablesResponse, InterruptSessionResponse,
    KillSessionResponse, ListSessionsResponse, McpWorkspaceChannelResponse, NewSessionResponse,
    ReassignSessionResponse, RegisterMcpWorkspaceResponse, RestartSessionResponse,
    RestoreSessionResponse, ResumeSessionResponse, ServerStatusResponse,
    SetServerConfigurationResponse, ShutdownServerResponse, StartSessionResponse,
    SuspendAllResponse, SuspendSessionResponse, UpdateClientMetadataResponse,
};
use simple_logger::SimpleLogger;
use swagger::{AuthData, ContextBuilder, EmptyContext, Push, XSpanIdString};

type ClientContext = swagger::make_context_ty!(
    ContextBuilder,
    EmptyContext,
    Option<AuthData>,
    XSpanIdString
);

#[derive(Parser, Debug)]
#[clap(
    name = "Kallichore API",
    version = "1.0.0",
    about = "CLI access to Kallichore API"
)]
struct Cli {
    #[clap(subcommand)]
    operation: Operation,

    /// Address or hostname of the server hosting this API, including optional port
    #[clap(short = 'a', long, default_value = "http://localhost")]
    server_address: String,

    /// Path to the client private key if using client-side TLS authentication
    #[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "ios")))]
    #[clap(long, requires_all(&["client_certificate", "server_certificate"]))]
    client_key: Option<String>,

    /// Path to the client's public certificate associated with the private key
    #[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "ios")))]
    #[clap(long, requires_all(&["client_key", "server_certificate"]))]
    client_certificate: Option<String>,

    /// Path to CA certificate used to authenticate the server
    #[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "ios")))]
    #[clap(long)]
    server_certificate: Option<String>,

    /// If set, write output to file instead of stdout
    #[clap(short, long)]
    output_file: Option<String>,

    #[command(flatten)]
    verbosity: clap_verbosity_flag::Verbosity,

    /// Don't ask for any confirmation prompts
    #[allow(dead_code)]
    #[clap(short, long)]
    force: bool,

    /// Bearer token if used for authentication
    #[arg(env = "KALLICHORE_API_BEARER_TOKEN", hide_env = true)]
    bearer_token: Option<String>,
}

#[derive(Parser, Debug)]
enum Operation {
    /// Notify the server that a client is connected
    ClientHeartbeat {
        #[clap(value_parser = parse_json::<models::ClientHeartbeat>)]
        client_heartbeat: models::ClientHeartbeat,
    },
    /// Get the server configuration
    GetServerConfiguration {},
    /// Get the state of the suspend store
    GetSuspendStore {},
    /// List active sessions
    ListSessions {},
    /// Create a new session
    NewSession {
        #[clap(value_parser = parse_json::<models::NewSession>)]
        new_session: models::NewSession,
    },
    /// Register a Positron workspace with the MCP server
    RegisterMcpWorkspace {
        #[clap(value_parser = parse_json::<models::McpWorkspaceRegistration>)]
        mcp_workspace_registration: models::McpWorkspaceRegistration,
    },
    /// Get server status and information
    ServerStatus {},
    /// Change the server configuration
    SetServerConfiguration {
        #[clap(value_parser = parse_json::<models::ServerConfiguration>)]
        server_configuration: models::ServerConfiguration,
    },
    /// Shut down all sessions and the server itself
    ShutdownServer {
        #[clap(value_parser = parse_json::<models::ShutdownServer>)]
        shutdown_server: Option<models::ShutdownServer>,
    },
    /// Suspend several sessions
    SuspendAll {
        #[clap(value_parser = parse_json::<models::SuspendAll>)]
        suspend_all: models::SuspendAll,
    },
    /// Adopt an existing session
    AdoptSession {
        session_id: String,
        #[clap(value_parser = parse_json::<models::ConnectionInfo>)]
        connection_info: models::ConnectionInfo,
    },
    /// Cancel a suspend in progress
    CancelSuspend { session_id: String },
    /// Upgrade to a WebSocket or domain socket for channel communication
    ChannelsUpgrade { session_id: String },
    /// Get Jupyter connection information for the session
    ConnectionInfo { session_id: String },
    /// Delete session
    DeleteSession { session_id: String },
    /// Deregister a Positron workspace
    DeregisterMcpWorkspace { workspace_id: String },
    /// Execute code and return results
    ExecuteCode {
        session_id: String,
        #[clap(value_parser = parse_json::<models::ExecuteRequest>)]
        execute_request: models::ExecuteRequest,
    },
    /// Get session details
    GetSession { session_id: String },
    /// Get the session's execution history
    GetSessionHistory { session_id: String },
    /// Get the variables a suspended session saved
    GetSuspendedVariables { session_id: String },
    /// Interrupt session
    InterruptSession { session_id: String },
    /// Force quit session
    KillSession { session_id: String },
    /// Upgrade to a WebSocket carrying the MCP frontend channel
    McpWorkspaceChannel { workspace_id: String },
    /// Give a suspended session to another workspace
    ReassignSession {
        session_id: String,
        #[clap(value_parser = parse_json::<models::ReassignSession>)]
        reassign_session: models::ReassignSession,
    },
    /// Restart a session
    RestartSession {
        session_id: String,
        #[clap(value_parser = parse_json::<models::RestartSession>)]
        restart_session: Option<models::RestartSession>,
    },
    /// Control the restore of a resumed session
    RestoreSession {
        session_id: String,
        #[clap(value_parser = parse_json::<models::RestoreAction>)]
        restore_action: models::RestoreAction,
    },
    /// Resume a suspended session
    ResumeSession {
        session_id: String,
        #[clap(value_parser = parse_json::<models::ResumeSession>)]
        resume_session: Option<models::ResumeSession>,
    },
    /// Start a session
    StartSession { session_id: String },
    /// Suspend a session
    SuspendSession {
        session_id: String,
        #[clap(value_parser = parse_json::<models::SuspendSession>)]
        suspend_session: models::SuspendSession,
    },
    /// Replace a session's client metadata
    UpdateClientMetadata {
        session_id: String,
        #[clap(value_parser = parse_json::<models::UpdateClientMetadata>)]
        update_client_metadata: models::UpdateClientMetadata,
    },
}

#[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "ios")))]
fn create_client(
    args: &Cli,
    context: ClientContext,
) -> Result<Box<dyn ApiNoContext<ClientContext>>> {
    if args.client_certificate.is_some() {
        debug!("Using mutual TLS");
        let client = Client::try_new_https_mutual(
            &args.server_address,
            args.server_certificate.clone().unwrap(),
            args.client_key.clone().unwrap(),
            args.client_certificate.clone().unwrap(),
        )
        .context("Failed to create HTTPS client")?;
        Ok(Box::new(client.with_context(context)))
    } else if args.server_certificate.is_some() {
        debug!("Using TLS with pinned server certificate");
        let client = Client::try_new_https_pinned(
            &args.server_address,
            args.server_certificate.clone().unwrap(),
        )
        .context("Failed to create HTTPS client")?;
        Ok(Box::new(client.with_context(context)))
    } else {
        debug!("Using client without certificates");
        let client =
            Client::try_new(&args.server_address).context("Failed to create HTTP(S) client")?;
        Ok(Box::new(client.with_context(context)))
    }
}

#[cfg(any(target_os = "macos", target_os = "windows", target_os = "ios"))]
fn create_client(
    args: &Cli,
    context: ClientContext,
) -> Result<Box<dyn ApiNoContext<ClientContext>>> {
    let client =
        Client::try_new(&args.server_address).context("Failed to create HTTP(S) client")?;
    Ok(Box::new(client.with_context(context)))
}

#[tokio::main]
async fn main() -> Result<()> {
    let args = Cli::parse();
    if let Some(log_level) = args.verbosity.log_level() {
        SimpleLogger::new()
            .with_level(log_level.to_level_filter())
            .init()?;
    }

    debug!("Arguments: {:?}", &args);

    let mut auth_data: Option<AuthData> = None;

    if let Some(ref bearer_token) = args.bearer_token {
        debug!("Using bearer token");
        auth_data = AuthData::bearer(bearer_token);
    }

    #[allow(trivial_casts)]
    let context = swagger::make_context!(
        ContextBuilder,
        EmptyContext,
        auth_data,
        XSpanIdString::default()
    );

    let client = create_client(&args, context)?;

    let result = match args.operation {
        Operation::ClientHeartbeat { client_heartbeat } => {
            info!("Performing a ClientHeartbeat request");

            let result = client.client_heartbeat(client_heartbeat).await?;
            debug!("Result: {:?}", result);

            match result {
                ClientHeartbeatResponse::HeartbeatReceived(body) => {
                    "HeartbeatReceived\n".to_string() + &serde_json::to_string_pretty(&body)?
                }
            }
        }
        Operation::GetServerConfiguration {} => {
            info!("Performing a GetServerConfiguration request");

            let result = client.get_server_configuration().await?;
            debug!("Result: {:?}", result);

            match result {
                GetServerConfigurationResponse::TheCurrentServerConfiguration(body) => {
                    "TheCurrentServerConfiguration\n".to_string()
                        + &serde_json::to_string_pretty(&body)?
                }
                GetServerConfigurationResponse::FailedToGetConfiguration(body) => {
                    "FailedToGetConfiguration\n".to_string() + &serde_json::to_string_pretty(&body)?
                }
            }
        }
        Operation::GetSuspendStore {} => {
            info!("Performing a GetSuspendStore request");

            let result = client.get_suspend_store().await?;
            debug!("Result: {:?}", result);

            match result {
                GetSuspendStoreResponse::TheSuspendStore(body) => {
                    "TheSuspendStore\n".to_string() + &serde_json::to_string_pretty(&body)?
                }
                GetSuspendStoreResponse::SuspendIsNotEnabled(body) => {
                    "SuspendIsNotEnabled\n".to_string() + &serde_json::to_string_pretty(&body)?
                }
                GetSuspendStoreResponse::Unauthorized => "Unauthorized\n".to_string(),
            }
        }
        Operation::ListSessions {} => {
            info!("Performing a ListSessions request");

            let result = client.list_sessions().await?;
            debug!("Result: {:?}", result);

            match result {
                ListSessionsResponse::ListOfActiveSessions(body) => {
                    "ListOfActiveSessions\n".to_string() + &serde_json::to_string_pretty(&body)?
                }
            }
        }
        Operation::NewSession { new_session } => {
            info!("Performing a NewSession request");

            let result = client.new_session(new_session).await?;
            debug!("Result: {:?}", result);

            match result {
                NewSessionResponse::TheSessionID(body) => {
                    "TheSessionID\n".to_string() + &serde_json::to_string_pretty(&body)?
                }
                NewSessionResponse::InvalidRequest(body) => {
                    "InvalidRequest\n".to_string() + &serde_json::to_string_pretty(&body)?
                }
                NewSessionResponse::Unauthorized => "Unauthorized\n".to_string(),
            }
        }
        Operation::RegisterMcpWorkspace {
            mcp_workspace_registration,
        } => {
            info!("Performing a RegisterMcpWorkspace request");

            let result = client
                .register_mcp_workspace(mcp_workspace_registration)
                .await?;
            debug!("Result: {:?}", result);

            match result {
                RegisterMcpWorkspaceResponse::WorkspaceRegistered(body) => {
                    "WorkspaceRegistered\n".to_string() + &serde_json::to_string_pretty(&body)?
                }
                RegisterMcpWorkspaceResponse::InvalidRequest(body) => {
                    "InvalidRequest\n".to_string() + &serde_json::to_string_pretty(&body)?
                }
                RegisterMcpWorkspaceResponse::Unauthorized => "Unauthorized\n".to_string(),
            }
        }
        Operation::ServerStatus {} => {
            info!("Performing a ServerStatus request");

            let result = client.server_status().await?;
            debug!("Result: {:?}", result);

            match result {
                ServerStatusResponse::ServerStatusAndInformation(body) => {
                    "ServerStatusAndInformation\n".to_string()
                        + &serde_json::to_string_pretty(&body)?
                }
                ServerStatusResponse::Error(body) => {
                    "Error\n".to_string() + &serde_json::to_string_pretty(&body)?
                }
            }
        }
        Operation::SetServerConfiguration {
            server_configuration,
        } => {
            info!("Performing a SetServerConfiguration request");

            let result = client
                .set_server_configuration(server_configuration)
                .await?;
            debug!("Result: {:?}", result);

            match result {
                SetServerConfigurationResponse::ConfigurationUpdated(body) => {
                    "ConfigurationUpdated\n".to_string() + &serde_json::to_string_pretty(&body)?
                }
                SetServerConfigurationResponse::Error(body) => {
                    "Error\n".to_string() + &serde_json::to_string_pretty(&body)?
                }
                SetServerConfigurationResponse::Unauthorized => "Unauthorized\n".to_string(),
            }
        }
        Operation::ShutdownServer { shutdown_server } => {
            info!("Performing a ShutdownServer request");

            let result = client.shutdown_server(shutdown_server).await?;
            debug!("Result: {:?}", result);

            match result {
                ShutdownServerResponse::ShuttingDown(body) => {
                    "ShuttingDown\n".to_string() + &serde_json::to_string_pretty(&body)?
                }
                ShutdownServerResponse::ShutdownFailed(body) => {
                    "ShutdownFailed\n".to_string() + &serde_json::to_string_pretty(&body)?
                }
                ShutdownServerResponse::Unauthorized => "Unauthorized\n".to_string(),
            }
        }
        Operation::SuspendAll { suspend_all } => {
            info!("Performing a SuspendAll request");

            let result = client.suspend_all(suspend_all).await?;
            debug!("Result: {:?}", result);

            match result {
                SuspendAllResponse::Results(body) => {
                    "Results\n".to_string() + &serde_json::to_string_pretty(&body)?
                }
                SuspendAllResponse::Refused(body) => {
                    "Refused\n".to_string() + &serde_json::to_string_pretty(&body)?
                }
                SuspendAllResponse::InvalidRequest(body) => {
                    "InvalidRequest\n".to_string() + &serde_json::to_string_pretty(&body)?
                }
                SuspendAllResponse::Unauthorized => "Unauthorized\n".to_string(),
            }
        }
        Operation::AdoptSession {
            session_id,
            connection_info,
        } => {
            info!("Performing a AdoptSession request on {:?}", (&session_id));

            let result = client.adopt_session(session_id, connection_info).await?;
            debug!("Result: {:?}", result);

            match result {
                AdoptSessionResponse::Adopted(body) => {
                    "Adopted\n".to_string() + &serde_json::to_string_pretty(&body)?
                }
                AdoptSessionResponse::AdoptionFailed(body) => {
                    "AdoptionFailed\n".to_string() + &serde_json::to_string_pretty(&body)?
                }
                AdoptSessionResponse::SessionNotFound => "SessionNotFound\n".to_string(),
                AdoptSessionResponse::Unauthorized => "Unauthorized\n".to_string(),
            }
        }
        Operation::CancelSuspend { session_id } => {
            info!("Performing a CancelSuspend request on {:?}", (&session_id));

            let result = client.cancel_suspend(session_id).await?;
            debug!("Result: {:?}", result);

            match result {
                CancelSuspendResponse::CancelRequested(body) => {
                    "CancelRequested\n".to_string() + &serde_json::to_string_pretty(&body)?
                }
                CancelSuspendResponse::InvalidRequest(body) => {
                    "InvalidRequest\n".to_string() + &serde_json::to_string_pretty(&body)?
                }
                CancelSuspendResponse::SessionNotFound => "SessionNotFound\n".to_string(),
                CancelSuspendResponse::Unauthorized => "Unauthorized\n".to_string(),
            }
        }
        Operation::ChannelsUpgrade { session_id } => {
            info!(
                "Performing a ChannelsUpgrade request on {:?}",
                (&session_id)
            );

            let result = client.channels_upgrade(session_id).await?;
            debug!("Result: {:?}", result);

            match result {
                ChannelsUpgradeResponse::UpgradedConnection(body) => {
                    "UpgradedConnection\n".to_string() + &serde_json::to_string_pretty(&body)?
                }
                ChannelsUpgradeResponse::InvalidRequest(body) => {
                    "InvalidRequest\n".to_string() + &serde_json::to_string_pretty(&body)?
                }
                ChannelsUpgradeResponse::Unauthorized => "Unauthorized\n".to_string(),
                ChannelsUpgradeResponse::SessionNotFound => "SessionNotFound\n".to_string(),
            }
        }
        Operation::ConnectionInfo { session_id } => {
            info!("Performing a ConnectionInfo request on {:?}", (&session_id));

            let result = client.connection_info(session_id).await?;
            debug!("Result: {:?}", result);

            match result {
                ConnectionInfoResponse::ConnectionInfo(body) => {
                    "ConnectionInfo\n".to_string() + &serde_json::to_string_pretty(&body)?
                }
                ConnectionInfoResponse::Failed(body) => {
                    "Failed\n".to_string() + &serde_json::to_string_pretty(&body)?
                }
                ConnectionInfoResponse::Unauthorized => "Unauthorized\n".to_string(),
                ConnectionInfoResponse::SessionNotFound => "SessionNotFound\n".to_string(),
            }
        }
        Operation::DeleteSession { session_id } => {
            prompt(
                args.force,
                "This will delete the given entry, are you sure?",
            )?;
            info!("Performing a DeleteSession request on {:?}", (&session_id));

            let result = client.delete_session(session_id).await?;
            debug!("Result: {:?}", result);

            match result {
                DeleteSessionResponse::SessionDeleted(body) => {
                    "SessionDeleted\n".to_string() + &serde_json::to_string_pretty(&body)?
                }
                DeleteSessionResponse::FailedToDeleteSession(body) => {
                    "FailedToDeleteSession\n".to_string() + &serde_json::to_string_pretty(&body)?
                }
                DeleteSessionResponse::Unauthorized => "Unauthorized\n".to_string(),
                DeleteSessionResponse::SessionNotFound => "SessionNotFound\n".to_string(),
            }
        }
        Operation::DeregisterMcpWorkspace { workspace_id } => {
            prompt(
                args.force,
                "This will delete the given entry, are you sure?",
            )?;
            info!(
                "Performing a DeregisterMcpWorkspace request on {:?}",
                (&workspace_id)
            );

            let result = client.deregister_mcp_workspace(workspace_id).await?;
            debug!("Result: {:?}", result);

            match result {
                DeregisterMcpWorkspaceResponse::WorkspaceDeregistered => {
                    "WorkspaceDeregistered\n".to_string()
                }
                DeregisterMcpWorkspaceResponse::Unauthorized => "Unauthorized\n".to_string(),
                DeregisterMcpWorkspaceResponse::WorkspaceNotFound => {
                    "WorkspaceNotFound\n".to_string()
                }
            }
        }
        Operation::ExecuteCode {
            session_id,
            execute_request,
        } => {
            info!("Performing a ExecuteCode request on {:?}", (&session_id));

            let result = client.execute_code(session_id, execute_request).await?;
            debug!("Result: {:?}", result);

            match result {
                ExecuteCodeResponse::ExecutionCompleted(body) => {
                    "ExecutionCompleted\n".to_string() + &serde_json::to_string_pretty(&body)?
                }
                ExecuteCodeResponse::InvalidRequest(body) => {
                    "InvalidRequest\n".to_string() + &serde_json::to_string_pretty(&body)?
                }
                ExecuteCodeResponse::Unauthorized => "Unauthorized\n".to_string(),
                ExecuteCodeResponse::SessionNotFound => "SessionNotFound\n".to_string(),
                ExecuteCodeResponse::ExecutionTimedOut(body) => {
                    "ExecutionTimedOut\n".to_string() + &serde_json::to_string_pretty(&body)?
                }
            }
        }
        Operation::GetSession { session_id } => {
            info!("Performing a GetSession request on {:?}", (&session_id));

            let result = client.get_session(session_id).await?;
            debug!("Result: {:?}", result);

            match result {
                GetSessionResponse::SessionDetails(body) => {
                    "SessionDetails\n".to_string() + &serde_json::to_string_pretty(&body)?
                }
                GetSessionResponse::FailedToGetSession(body) => {
                    "FailedToGetSession\n".to_string() + &serde_json::to_string_pretty(&body)?
                }
                GetSessionResponse::SessionNotFound => "SessionNotFound\n".to_string(),
            }
        }
        Operation::GetSessionHistory { session_id } => {
            info!(
                "Performing a GetSessionHistory request on {:?}",
                (&session_id)
            );

            let result = client.get_session_history(session_id).await?;
            debug!("Result: {:?}", result);

            match result {
                GetSessionHistoryResponse::ExecutionHistory(body) => {
                    "ExecutionHistory\n".to_string() + &serde_json::to_string_pretty(&body)?
                }
                GetSessionHistoryResponse::Unauthorized => "Unauthorized\n".to_string(),
                GetSessionHistoryResponse::SessionNotFound => "SessionNotFound\n".to_string(),
            }
        }
        Operation::GetSuspendedVariables { session_id } => {
            info!(
                "Performing a GetSuspendedVariables request on {:?}",
                (&session_id)
            );

            let result = client.get_suspended_variables(session_id).await?;
            debug!("Result: {:?}", result);

            match result {
                GetSuspendedVariablesResponse::SavedVariables(body) => {
                    "SavedVariables\n".to_string() + &serde_json::to_string_pretty(&body)?
                }
                GetSuspendedVariablesResponse::InvalidRequest(body) => {
                    "InvalidRequest\n".to_string() + &serde_json::to_string_pretty(&body)?
                }
                GetSuspendedVariablesResponse::SessionNotFound => "SessionNotFound\n".to_string(),
                GetSuspendedVariablesResponse::Unauthorized => "Unauthorized\n".to_string(),
            }
        }
        Operation::InterruptSession { session_id } => {
            info!(
                "Performing a InterruptSession request on {:?}",
                (&session_id)
            );

            let result = client.interrupt_session(session_id).await?;
            debug!("Result: {:?}", result);

            match result {
                InterruptSessionResponse::Interrupted(body) => {
                    "Interrupted\n".to_string() + &serde_json::to_string_pretty(&body)?
                }
                InterruptSessionResponse::InterruptFailed(body) => {
                    "InterruptFailed\n".to_string() + &serde_json::to_string_pretty(&body)?
                }
                InterruptSessionResponse::Unauthorized => "Unauthorized\n".to_string(),
                InterruptSessionResponse::SessionNotFound => "SessionNotFound\n".to_string(),
            }
        }
        Operation::KillSession { session_id } => {
            info!("Performing a KillSession request on {:?}", (&session_id));

            let result = client.kill_session(session_id).await?;
            debug!("Result: {:?}", result);

            match result {
                KillSessionResponse::Killed(body) => {
                    "Killed\n".to_string() + &serde_json::to_string_pretty(&body)?
                }
                KillSessionResponse::KillFailed(body) => {
                    "KillFailed\n".to_string() + &serde_json::to_string_pretty(&body)?
                }
                KillSessionResponse::Unauthorized => "Unauthorized\n".to_string(),
                KillSessionResponse::SessionNotFound => "SessionNotFound\n".to_string(),
            }
        }
        Operation::McpWorkspaceChannel { workspace_id } => {
            info!(
                "Performing a McpWorkspaceChannel request on {:?}",
                (&workspace_id)
            );

            let result = client.mcp_workspace_channel(workspace_id).await?;
            debug!("Result: {:?}", result);

            match result {
                McpWorkspaceChannelResponse::UpgradedConnection => {
                    "UpgradedConnection\n".to_string()
                }
                McpWorkspaceChannelResponse::InvalidRequest(body) => {
                    "InvalidRequest\n".to_string() + &serde_json::to_string_pretty(&body)?
                }
                McpWorkspaceChannelResponse::Unauthorized => "Unauthorized\n".to_string(),
                McpWorkspaceChannelResponse::WorkspaceNotFound => "WorkspaceNotFound\n".to_string(),
            }
        }
        Operation::ReassignSession {
            session_id,
            reassign_session,
        } => {
            info!(
                "Performing a ReassignSession request on {:?}",
                (&session_id)
            );

            let result = client
                .reassign_session(session_id, reassign_session)
                .await?;
            debug!("Result: {:?}", result);

            match result {
                ReassignSessionResponse::Reassigned(body) => {
                    "Reassigned\n".to_string() + &serde_json::to_string_pretty(&body)?
                }
                ReassignSessionResponse::InvalidRequest(body) => {
                    "InvalidRequest\n".to_string() + &serde_json::to_string_pretty(&body)?
                }
                ReassignSessionResponse::SessionNotFound => "SessionNotFound\n".to_string(),
                ReassignSessionResponse::Unauthorized => "Unauthorized\n".to_string(),
            }
        }
        Operation::RestartSession {
            session_id,
            restart_session,
        } => {
            info!("Performing a RestartSession request on {:?}", (&session_id));

            let result = client.restart_session(session_id, restart_session).await?;
            debug!("Result: {:?}", result);

            match result {
                RestartSessionResponse::Restarted(body) => {
                    "Restarted\n".to_string() + &serde_json::to_string_pretty(&body)?
                }
                RestartSessionResponse::RestartFailed(body) => {
                    "RestartFailed\n".to_string() + &serde_json::to_string_pretty(&body)?
                }
                RestartSessionResponse::Unauthorized => "Unauthorized\n".to_string(),
                RestartSessionResponse::SessionNotFound => "SessionNotFound\n".to_string(),
            }
        }
        Operation::RestoreSession {
            session_id,
            restore_action,
        } => {
            info!("Performing a RestoreSession request on {:?}", (&session_id));

            let result = client.restore_session(session_id, restore_action).await?;
            debug!("Result: {:?}", result);

            match result {
                RestoreSessionResponse::Done(body) => {
                    "Done\n".to_string() + &serde_json::to_string_pretty(&body)?
                }
                RestoreSessionResponse::InvalidRequest(body) => {
                    "InvalidRequest\n".to_string() + &serde_json::to_string_pretty(&body)?
                }
                RestoreSessionResponse::SessionNotFound => "SessionNotFound\n".to_string(),
                RestoreSessionResponse::Unauthorized => "Unauthorized\n".to_string(),
            }
        }
        Operation::ResumeSession {
            session_id,
            resume_session,
        } => {
            info!("Performing a ResumeSession request on {:?}", (&session_id));

            let result = client.resume_session(session_id, resume_session).await?;
            debug!("Result: {:?}", result);

            match result {
                ResumeSessionResponse::Resumed(body) => {
                    "Resumed\n".to_string() + &serde_json::to_string_pretty(&body)?
                }
                ResumeSessionResponse::ResumeFailed(body) => {
                    "ResumeFailed\n".to_string() + &serde_json::to_string_pretty(&body)?
                }
                ResumeSessionResponse::InvalidRequest(body) => {
                    "InvalidRequest\n".to_string() + &serde_json::to_string_pretty(&body)?
                }
                ResumeSessionResponse::SessionNotFound => "SessionNotFound\n".to_string(),
                ResumeSessionResponse::Unauthorized => "Unauthorized\n".to_string(),
            }
        }
        Operation::StartSession { session_id } => {
            info!("Performing a StartSession request on {:?}", (&session_id));

            let result = client.start_session(session_id).await?;
            debug!("Result: {:?}", result);

            match result {
                StartSessionResponse::Started(body) => {
                    "Started\n".to_string() + &serde_json::to_string_pretty(&body)?
                }
                StartSessionResponse::StartFailed(body) => {
                    "StartFailed\n".to_string() + &serde_json::to_string_pretty(&body)?
                }
                StartSessionResponse::SessionNotFound => "SessionNotFound\n".to_string(),
                StartSessionResponse::Unauthorized => "Unauthorized\n".to_string(),
            }
        }
        Operation::SuspendSession {
            session_id,
            suspend_session,
        } => {
            info!("Performing a SuspendSession request on {:?}", (&session_id));

            let result = client.suspend_session(session_id, suspend_session).await?;
            debug!("Result: {:?}", result);

            match result {
                SuspendSessionResponse::DryRunResult(body) => {
                    "DryRunResult\n".to_string() + &serde_json::to_string_pretty(&body)?
                }
                SuspendSessionResponse::SuspendStarted(body) => {
                    "SuspendStarted\n".to_string() + &serde_json::to_string_pretty(&body)?
                }
                SuspendSessionResponse::TheSessionCannotBeSuspended(body) => {
                    "TheSessionCannotBeSuspended\n".to_string()
                        + &serde_json::to_string_pretty(&body)?
                }
                SuspendSessionResponse::InvalidRequest(body) => {
                    "InvalidRequest\n".to_string() + &serde_json::to_string_pretty(&body)?
                }
                SuspendSessionResponse::SessionNotFound => "SessionNotFound\n".to_string(),
                SuspendSessionResponse::Unauthorized => "Unauthorized\n".to_string(),
            }
        }
        Operation::UpdateClientMetadata {
            session_id,
            update_client_metadata,
        } => {
            info!(
                "Performing a UpdateClientMetadata request on {:?}",
                (&session_id)
            );

            let result = client
                .update_client_metadata(session_id, update_client_metadata)
                .await?;
            debug!("Result: {:?}", result);

            match result {
                UpdateClientMetadataResponse::Updated(body) => {
                    "Updated\n".to_string() + &serde_json::to_string_pretty(&body)?
                }
                UpdateClientMetadataResponse::InvalidRequest(body) => {
                    "InvalidRequest\n".to_string() + &serde_json::to_string_pretty(&body)?
                }
                UpdateClientMetadataResponse::SessionNotFound => "SessionNotFound\n".to_string(),
                UpdateClientMetadataResponse::Unauthorized => "Unauthorized\n".to_string(),
            }
        }
    };

    if let Some(output_file) = args.output_file {
        std::fs::write(output_file, result)?
    } else {
        println!("{}", result);
    }
    Ok(())
}

fn prompt(force: bool, text: &str) -> Result<()> {
    if force || Confirm::new().with_prompt(text).interact()? {
        Ok(())
    } else {
        Err(anyhow!("Aborting"))
    }
}

// May be unused if all inputs are primitive types
#[allow(dead_code)]
fn parse_json<T: serde::de::DeserializeOwned>(json_string: &str) -> Result<T> {
    serde_json::from_str(json_string).map_err(|err| anyhow!("Error parsing input: {}", err))
}
