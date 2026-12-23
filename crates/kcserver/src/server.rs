//
// server.rs
//
// Copyright (C) 2024-2025 Posit Software, PBC. All rights reserved.
// Licensed under the Elastic License 2.0. See LICENSE.txt for license information.
//
//

//! Main library entry point for kallichore_api implementation.

#![allow(unused_imports)]

use crate::process_control;
use crate::resource_monitor::{self, ResourceMonitorConfig};
use crate::websocket_service::ApiWebsocketExt;
use anyhow::anyhow;
use async_trait::async_trait;
use chrono::Utc;
use futures::future::BoxFuture;
use futures::{future, SinkExt, Stream, StreamExt, TryFutureExt, TryStreamExt};
use http_body_util::combinators::BoxBody;
use http_body_util::{BodyExt, Empty, Full};
use hyper::body::Incoming;
use hyper::header::{HeaderValue, CONNECTION, SEC_WEBSOCKET_ACCEPT, SEC_WEBSOCKET_KEY, UPGRADE};
use hyper::service::Service;
use hyper::upgrade::Upgraded;
use hyper::{Response, StatusCode};
use hyper_util::rt::{TokioExecutor, TokioIo};
use hyper_util::server::conn::auto::Builder as HttpBuilder;
use kallichore_api::models::{
    NewSession200Response, ServerConfigurationLogLevel, ServerStatus, SuspendReason,
};
use log::info;
use log::trace;
use serde_json::json;
use std::future::Future;
use std::marker::PhantomData;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, RwLock};
use std::task::{Context, Poll};
use std::{any, env};
use swagger::auth::MakeAllowAllAuthenticator;
use swagger::{AuthData, ContextBuilder, EmptyContext};
use swagger::{Authorization, Push};
use swagger::{Has, XSpanIdString};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
#[cfg(unix)]
use tokio::net::UnixListener;
#[cfg(unix)]
use tokio::signal::unix::{signal, SignalKind};
use tokio::sync::mpsc::{self, Sender};
use tokio::time::MissedTickBehavior;
use tokio_tungstenite::tungstenite::handshake::derive_accept_key;
use tokio_tungstenite::tungstenite::protocol::Role;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::WebSocketStream;
use tower::ServiceExt;

use kallichore_api::models::ConnectionInfo;
use kallichore_api::server::MakeService;
use kallichore_api::{Api, ClientHeartbeatResponse, ListSessionsResponse};
use std::error::Error;
use swagger::ApiError;

use crate::client_session::ClientSession;
use crate::connection_file::{self, ConnectionFile};
use crate::error::KSError;
use crate::kernel_session::{self, ExecuteError, ExecuteOptions, KernelSession};
use crate::registration_file::RegistrationFile;
use crate::registration_socket::HandshakeResult;
use crate::suspend::{self, restore::ResumeError, store::RecordState, SuspendError};
use crate::websocket_service::WebsocketInterceptorMakeService;
use crate::working_dir;
use crate::zmq_ws_proxy::{self, ZmqWsProxy};
use kallichore_api::{
    models, AdoptSessionResponse, ChannelsUpgradeResponse, ConnectionInfoResponse,
    DeleteSessionResponse, DeregisterMcpWorkspaceResponse, ExecuteCodeResponse,
    GetSessionHistoryResponse, GetSessionResponse, InterruptSessionResponse, KillSessionResponse,
    McpWorkspaceChannelResponse, NewSessionResponse, RegisterMcpWorkspaceResponse,
    RestartSessionResponse, ShutdownServerResponse, StartSessionResponse,
};
use kallichore_api::{
    CancelSuspendResponse, GetSuspendStoreResponse, GetSuspendedVariablesResponse,
    ReassignSessionResponse, RestoreSessionResponse, ResumeSessionResponse,
    SetServerConfigurationResponse, SuspendAllResponse, SuspendSessionResponse,
    UpdateClientMetadataResponse,
};
use kcshared::{
    handshake_protocol::{HandshakeStatus, HandshakeVersion},
    jupyter_message::{JupyterChannel, JupyterMessage, JupyterMessageHeader},
    kernel_message::KernelMessage,
    websocket_message::WebsocketMessage,
};

use crate::kernel_session::make_message_id;
use tokio::sync::broadcast;

/// Build a plain-text HTTP response.
fn text_response(
    status: StatusCode,
    message: String,
) -> Response<BoxBody<bytes::Bytes, std::io::Error>> {
    let body = Full::new(bytes::Bytes::from(message))
        .map_err(|_| std::io::Error::new(std::io::ErrorKind::Other, "infallible"))
        .boxed();
    let mut response = Response::new(body);
    *response.status_mut() = status;
    response
}

// Enum to handle different listener types in server
#[cfg(all(unix, not(windows)))]
pub enum ServerListener {
    Tcp(tokio::net::TcpListener),
    Unix(tokio::net::UnixListener),
}

#[cfg(windows)]
pub enum ServerListener {
    Tcp(tokio::net::TcpListener),
    NamedPipe(String), // Store the pipe name
}

#[cfg(not(any(unix, windows)))]
pub enum ServerListener {
    Tcp(tokio::net::TcpListener),
}

pub async fn create_with_listener(
    listener: ServerListener,
    server_id: String,
    token: Option<String>,
    idle_shutdown_hours: Option<u16>,
    log_level: Option<String>,
    #[cfg(unix)] socket_dir: Option<String>,
    _main_server_socket: Option<String>,
    resource_config: ResourceMonitorConfig,
) {
    match listener {
        ServerListener::Tcp(tcp_listener) => {
            #[cfg(unix)]
            create_tcp_server(
                tcp_listener,
                server_id,
                token,
                idle_shutdown_hours,
                log_level,
                socket_dir,
                resource_config,
            )
            .await;
            #[cfg(not(unix))]
            create_tcp_server(
                tcp_listener,
                server_id,
                token,
                idle_shutdown_hours,
                log_level,
                resource_config,
            )
            .await;
        }
        #[cfg(unix)]
        ServerListener::Unix(unix_listener) => {
            create_unix_server(
                unix_listener,
                server_id,
                token,
                idle_shutdown_hours,
                log_level,
                socket_dir,
                _main_server_socket,
                resource_config,
            )
            .await;
        }
        #[cfg(windows)]
        ServerListener::NamedPipe(pipe_name) => {
            create_named_pipe_server(
                pipe_name,
                server_id,
                token,
                idle_shutdown_hours,
                log_level,
                resource_config,
            )
            .await;
        }
    }
}

#[allow(dead_code)]
pub async fn create(
    listener: std::net::TcpListener,
    token: Option<String>,
    idle_shutdown_hours: Option<u16>,
    log_level: Option<String>,
) {
    // Convert std::net::TcpListener to tokio::net::TcpListener
    listener
        .set_nonblocking(true)
        .expect("Failed to set listener to non-blocking");
    let listener = tokio::net::TcpListener::from_std(listener)
        .expect("Failed to convert to tokio TcpListener");

    // Default resource monitor settings
    let resource_config = ResourceMonitorConfig::default();

    // Generate a fresh server ID for this standalone server instance
    let server_id = uuid::Uuid::new_v4().to_string();

    #[cfg(unix)]
    create_tcp_server(
        listener,
        server_id,
        token,
        idle_shutdown_hours,
        log_level,
        None,
        resource_config,
    )
    .await;
    #[cfg(not(unix))]
    create_tcp_server(
        listener,
        server_id,
        token,
        idle_shutdown_hours,
        log_level,
        resource_config,
    )
    .await;
}

struct ServerConfig {
    server_id: String,
    token: Option<String>,
    idle_shutdown_hours: Option<u16>,
    log_level: Option<String>,
    uses_domain_sockets_or_pipes: bool,
    resource_config: ResourceMonitorConfig,
    #[cfg(unix)]
    socket_dir: Option<String>,
    #[cfg(unix)]
    main_server_socket: Option<String>,
}

impl ServerConfig {
    #[cfg(unix)]
    fn new(
        server_id: String,
        token: Option<String>,
        idle_shutdown_hours: Option<u16>,
        log_level: Option<String>,
        uses_domain_sockets_or_pipes: bool,
        socket_dir: Option<String>,
        main_server_socket: Option<String>,
        resource_config: ResourceMonitorConfig,
    ) -> Self {
        Self {
            server_id,
            token,
            idle_shutdown_hours,
            log_level,
            uses_domain_sockets_or_pipes,
            resource_config,
            socket_dir,
            main_server_socket,
        }
    }

    #[cfg(not(unix))]
    fn new(
        server_id: String,
        token: Option<String>,
        idle_shutdown_hours: Option<u16>,
        log_level: Option<String>,
        uses_domain_sockets_or_pipes: bool,
        resource_config: ResourceMonitorConfig,
    ) -> Self {
        Self {
            server_id,
            token,
            idle_shutdown_hours,
            log_level,
            uses_domain_sockets_or_pipes,
            resource_config,
        }
    }

    fn effective_log_level(&self) -> Option<String> {
        match &self.log_level {
            Some(level) => Some(level.clone()),
            None => match env::var("RUST_LOG") {
                Ok(level) => Some(level),
                Err(_) => None,
            },
        }
    }

    #[cfg(unix)]
    fn create_server<C>(&self) -> Server<C> {
        Server::new(
            self.server_id.clone(),
            self.token.clone(),
            self.idle_shutdown_hours,
            self.effective_log_level(),
            self.uses_domain_sockets_or_pipes,
            self.socket_dir.clone(),
            self.main_server_socket.clone(),
            self.resource_config,
        )
    }

    #[cfg(not(unix))]
    fn create_server<C>(&self) -> Server<C> {
        Server::new(
            self.server_id.clone(),
            self.token.clone(),
            self.idle_shutdown_hours,
            self.effective_log_level(),
            self.uses_domain_sockets_or_pipes,
            self.resource_config,
        )
    }
}

// Generic server runner that handles signal management
async fn run_server_with_signals<T, C>(server_future: T, server: Server<C>, server_type: &str)
where
    T: Future<Output = ()>,
{
    suspend::policy::before_exit(server.socket_cleanup());

    #[cfg(unix)]
    {
        let mut sigterm =
            signal(SignalKind::terminate()).expect("Failed to register SIGTERM handler");
        let mut sigint =
            signal(SignalKind::interrupt()).expect("Failed to register SIGINT handler");

        // Keep serving while a signal-initiated shutdown runs; it exits the
        // process when done
        tokio::pin!(server_future);
        loop {
            tokio::select! {
                _ = &mut server_future => {
                    log::info!("{} server completed", server_type);
                    break;
                }
                _ = sigterm.recv() => {
                    log::info!("Received SIGTERM signal, initiating graceful shutdown");
                    handle_shutdown_signal(&server);
                }
                _ = sigint.recv() => {
                    log::info!("Received SIGINT signal, initiating graceful shutdown");
                    handle_shutdown_signal(&server);
                }
            }
        }
    }

    // On non-Unix systems, just run the server without signal handling
    #[cfg(not(unix))]
    {
        server_future.await;
        log::info!("{} server completed", server_type);
    }
}

async fn create_tcp_server(
    listener: tokio::net::TcpListener,
    server_id: String,
    token: Option<String>,
    idle_shutdown_hours: Option<u16>,
    log_level: Option<String>,
    #[cfg(unix)] socket_dir: Option<String>,
    resource_config: ResourceMonitorConfig,
) {
    #[cfg(unix)]
    let config = ServerConfig::new(
        server_id,
        token,
        idle_shutdown_hours,
        log_level,
        false,
        socket_dir,
        None,
        resource_config,
    );
    #[cfg(not(unix))]
    let config = ServerConfig::new(
        server_id,
        token,
        idle_shutdown_hours,
        log_level,
        false,
        resource_config,
    );
    let server = config.create_server();

    let service = WebsocketInterceptorMakeService::new(server.clone(), true);
    let service = MakeAllowAllAuthenticator::new(service, "cosmo");
    let service = kallichore_api::server::context::MakeAddContext::<_, EmptyContext>::new(service);
    let service = Arc::new(service);

    // Create the server future that accepts connections
    let server_future = async move {
        loop {
            let (stream, addr) = match listener.accept().await {
                Ok(conn) => conn,
                Err(e) => {
                    log::error!("Failed to accept connection: {}", e);
                    continue;
                }
            };

            let io = TokioIo::new(stream);
            let make_service = service.clone();

            tokio::spawn(async move {
                // Call the MakeService to get a new service instance for this connection
                let service_result = hyper::service::Service::call(&*make_service, &addr).await;
                let mut svc = match service_result {
                    Ok(svc) => svc,
                    Err(e) => {
                        log::error!("Failed to create service: {}", e);
                        return;
                    }
                };

                let builder = HttpBuilder::new(TokioExecutor::new());
                // Use serve_connection_with_upgrades to support WebSocket upgrades
                if let Err(e) = builder.serve_connection_with_upgrades(io, &mut svc).await {
                    // Connection shutdown errors are common and expected when clients
                    // disconnect - only log at debug level to avoid noise
                    log::debug!("TCP connection ended ({}): {}", addr, e);
                }
            });
        }
    };

    run_server_with_signals(server_future, server, "TCP").await;
}

#[cfg(unix)]
async fn create_unix_server(
    listener: tokio::net::UnixListener,
    server_id: String,
    token: Option<String>,
    idle_shutdown_hours: Option<u16>,
    log_level: Option<String>,
    socket_dir: Option<String>,
    main_server_socket: Option<String>,
    resource_config: ResourceMonitorConfig,
) {
    let config = ServerConfig::new(
        server_id,
        token,
        idle_shutdown_hours,
        log_level,
        true,
        socket_dir,
        main_server_socket.clone(),
        resource_config,
    );
    let server = config.create_server();

    // Domain sockets hand out a per-session endpoint instead of upgrading
    // session channels in place, so the interceptor is used only for the MCP
    // frontend channel here.
    let service = WebsocketInterceptorMakeService::new(server.clone(), false);
    let service = MakeAllowAllAuthenticator::new(service, "cosmo");
    let service = kallichore_api::server::context::MakeAddContext::<_, EmptyContext>::new(service);
    let service = Arc::new(service);

    // Clone socket path for use in the async block
    let socket_path_for_logging = main_server_socket.clone();

    // Create the server future that accepts connections on Unix domain socket
    let server_future = async move {
        loop {
            let (stream, _) = match listener.accept().await {
                Ok(conn) => conn,
                Err(e) => {
                    log::error!("Failed to accept Unix socket connection: {}", e);
                    continue;
                }
            };

            let io = TokioIo::new(stream);
            let make_service = service.clone();
            let socket_path = socket_path_for_logging.clone();

            tokio::spawn(async move {
                // For Unix sockets, we use () as the target since there's no addr
                let service_result = hyper::service::Service::call(&*make_service, &()).await;
                let mut svc = match service_result {
                    Ok(svc) => svc,
                    Err(e) => {
                        log::error!("Failed to create service: {}", e);
                        return;
                    }
                };

                let builder = HttpBuilder::new(TokioExecutor::new());
                // Use serve_connection_with_upgrades to support WebSocket upgrades
                if let Err(e) = builder.serve_connection_with_upgrades(io, &mut svc).await {
                    // Connection shutdown errors are common and expected when clients
                    // disconnect - only log at debug level to avoid noise
                    let socket_info = socket_path.as_deref().unwrap_or("unknown");

                    // Some clients keep the connection alive with a setting we
                    // can't control, which causes hyper to fail shutting the
                    // connection down. These "error shutting down connection"
                    // errors are harmless, so suppress them entirely while
                    // still logging every other kind of connection error.
                    if e.to_string().contains("error shutting down connection") {
                        return;
                    }

                    log::debug!("Unix socket connection ended ({}): {}", socket_info, e);
                }
            });
        }
    };

    run_server_with_signals(server_future, server, "Unix socket").await;
}

#[cfg(windows)]
async fn create_named_pipe_server(
    pipe_name: String,
    server_id: String,
    token: Option<String>,
    idle_shutdown_hours: Option<u16>,
    log_level: Option<String>,
    resource_config: ResourceMonitorConfig,
) {
    use tokio::net::windows::named_pipe::ServerOptions;

    let config = ServerConfig::new(
        server_id,
        token,
        idle_shutdown_hours,
        log_level,
        true,
        resource_config,
    );
    let server = config.create_server();

    // Named pipes hand out a per-session endpoint instead of upgrading session
    // channels in place, so the interceptor is used only for the MCP frontend
    // channel here.
    let service = WebsocketInterceptorMakeService::new(server, false);
    let service = MakeAllowAllAuthenticator::new(service, "cosmo");
    let service = kallichore_api::server::context::MakeAddContext::<_, EmptyContext>::new(service);
    let service = Arc::new(service);

    log::info!("Starting named pipe HTTP server on: {}", pipe_name);

    // Create the server future that accepts connections on named pipe
    let server_future = async move {
        loop {
            // Create a new named pipe server for each connection.
            //
            // TODO: `ServerOptions` creates the pipe with the process default
            // DACL. For owner-only access control (matching the Unix socket's
            // 0600 mode), create the pipe with a `SECURITY_ATTRIBUTES` whose
            // security descriptor grants access only to the current user's SID
            // (and SYSTEM). tokio does not expose security attributes, so this
            // means creating the pipe via raw `CreateNamedPipeW` and wrapping
            // the handle with `NamedPipeServer::from_raw_handle`. The bearer
            // token is the access gate in the meantime.
            let pipe_server = match ServerOptions::new().create(&pipe_name) {
                Ok(server) => server,
                Err(e) => {
                    log::error!("Failed to create named pipe server {}: {}", pipe_name, e);
                    break;
                }
            };

            // Wait for a client to connect
            if let Err(e) = pipe_server.connect().await {
                log::error!(
                    "Failed to connect client on named pipe {}: {}",
                    pipe_name,
                    e
                );
                continue;
            }

            log::info!("Client connected to named pipe: {}", pipe_name);

            let io = TokioIo::new(pipe_server);
            let make_service = service.clone();

            tokio::spawn(async move {
                // For named pipes, we use () as the target since there's no addr
                let service_result = hyper::service::Service::call(&*make_service, &()).await;
                let mut svc = match service_result {
                    Ok(svc) => svc,
                    Err(e) => {
                        log::error!("Failed to create service: {}", e);
                        return;
                    }
                };

                let builder = HttpBuilder::new(TokioExecutor::new());
                // Use serve_connection_with_upgrades to support WebSocket upgrades
                if let Err(e) = builder.serve_connection_with_upgrades(io, &mut svc).await {
                    // Connection shutdown errors are common and expected when clients
                    // disconnect - only log at debug level to avoid noise
                    log::debug!("Named pipe connection ended: {}", e);
                }
            });
        }
    };

    // Named pipes on Windows don't support Unix-style signals, so just run the server
    server_future.await;
}

#[derive(Clone)]
pub struct Server<C> {
    marker: PhantomData<C>,
    #[allow(dead_code)]
    token: Option<String>,
    started_time: std::time::Instant,
    /// A unique identifier generated each time the server starts. Reported in
    /// the server status so clients can detect when they are talking to a
    /// different server instance and therefore that a persisted bearer token
    /// may be stale.
    server_id: String,
    kernel_sessions: Arc<RwLock<Vec<KernelSession>>>,
    client_sessions: Arc<RwLock<Vec<ClientSession>>>,
    idle_nudge_tx: Sender<Option<u32>>,
    reserved_ports: Arc<RwLock<Vec<i32>>>,
    // Shared, thread-safe storage for the idle_shutdown_hours setting
    idle_shutdown_hours: Arc<RwLock<Option<u16>>>,
    #[allow(dead_code)]
    log_level: Option<String>, // Channel to signal changes to idle configuration
    idle_config_update_tx: Sender<Option<u16>>,
    // Shared, thread-safe storage for resource sampling interval in milliseconds (0 = disabled)
    resource_sample_interval_ms: Arc<RwLock<u64>>,
    // Channel to signal changes to resource sampling interval
    resource_interval_update_tx: Sender<u64>,
    // Shared, thread-safe storage for whether child processes count towards a
    // session's reported resource usage
    resource_include_children: Arc<RwLock<bool>>,
    // Track whether this server is using Unix domain sockets
    #[cfg(unix)]
    #[allow(dead_code)]
    uses_domain_sockets: bool,
    // Track active domain socket paths for cleanup
    #[cfg(unix)]
    #[allow(dead_code)]
    active_domain_sockets: Arc<RwLock<Vec<PathBuf>>>,
    // Track the socket directory for Unix domain sockets
    #[cfg(unix)]
    #[allow(dead_code)]
    socket_dir: Option<String>,
    // Track whether this server is using named pipes
    #[cfg(windows)]
    #[allow(dead_code)]
    uses_named_pipes: bool,
    // Track the main server socket path if it was created by the server
    #[cfg(unix)]
    main_server_socket: Option<String>,
    // The MCP server: registered workspaces, tool state, and the on-demand
    // listener agents connect to
    mcp: Arc<crate::mcp::McpState>,
}

impl<C> Server<C> {
    #[cfg(unix)]
    pub fn new(
        server_id: String,
        token: Option<String>,
        idle_shutdown_hours: Option<u16>,
        log_level: Option<String>,
        uses_domain_sockets: bool,
        socket_dir: Option<String>,
        main_server_socket: Option<String>,
        resource_config: ResourceMonitorConfig,
    ) -> Self {
        // Create the list of kernel sessions we'll use throughout the server lifetime
        let kernel_sessions = Arc::new(RwLock::new(vec![]));

        // Create a shared, thread-safe storage for the idle_shutdown_hours setting
        let shared_idle_hours = Arc::new(RwLock::new(idle_shutdown_hours));

        // Create channels for idle nudging and configuration updates
        let (idle_nudge_tx, idle_nudge_rx) = mpsc::channel(256);
        let (idle_config_update_tx, idle_config_update_rx) = mpsc::channel(16);

        // Start the idle poll task
        Self::idle_poll_task(
            kernel_sessions.clone(),
            idle_nudge_rx,
            shared_idle_hours.clone(),
            idle_config_update_rx,
        );

        // Create shared storage and channel for resource sampling interval
        let shared_resource_interval = Arc::new(RwLock::new(resource_config.sample_interval_ms));
        let shared_include_children = Arc::new(RwLock::new(resource_config.include_children));
        let (resource_interval_update_tx, resource_interval_update_rx) = mpsc::channel(16);

        // Start the global resource monitor
        resource_monitor::start_global_resource_monitor(
            kernel_sessions.clone(),
            resource_config,
            resource_interval_update_rx,
            shared_resource_interval.clone(),
            shared_include_children.clone(),
        );

        let mcp = crate::mcp::McpState::new(kernel_sessions.clone(), idle_nudge_tx.clone());

        Server {
            token,
            mcp,
            started_time: std::time::Instant::now(),
            server_id,
            marker: PhantomData,
            kernel_sessions,
            client_sessions: Arc::new(RwLock::new(vec![])),
            reserved_ports: Arc::new(RwLock::new(vec![])),
            idle_nudge_tx,
            idle_shutdown_hours: shared_idle_hours,
            log_level,
            idle_config_update_tx,
            resource_sample_interval_ms: shared_resource_interval,
            resource_interval_update_tx,
            resource_include_children: shared_include_children,
            uses_domain_sockets,
            #[cfg(unix)]
            active_domain_sockets: Arc::new(RwLock::new(vec![])),
            #[cfg(unix)]
            socket_dir,
            #[cfg(unix)]
            main_server_socket,
        }
    }

    #[cfg(windows)]
    pub fn new(
        server_id: String,
        token: Option<String>,
        idle_shutdown_hours: Option<u16>,
        log_level: Option<String>,
        uses_named_pipes: bool,
        resource_config: ResourceMonitorConfig,
    ) -> Self {
        // Create the list of kernel sessions we'll use throughout the server lifetime
        let kernel_sessions = Arc::new(RwLock::new(vec![]));

        // Create a shared, thread-safe storage for the idle_shutdown_hours setting
        let shared_idle_hours = Arc::new(RwLock::new(idle_shutdown_hours));

        // Create channels for idle nudging and configuration updates
        let (idle_nudge_tx, idle_nudge_rx) = mpsc::channel(256);
        let (idle_config_update_tx, idle_config_update_rx) = mpsc::channel(16);

        // Start the idle poll task
        Self::idle_poll_task(
            kernel_sessions.clone(),
            idle_nudge_rx,
            shared_idle_hours.clone(),
            idle_config_update_rx,
        );

        // Create shared storage and channel for resource sampling interval
        let shared_resource_interval = Arc::new(RwLock::new(resource_config.sample_interval_ms));
        let shared_include_children = Arc::new(RwLock::new(resource_config.include_children));
        let (resource_interval_update_tx, resource_interval_update_rx) = mpsc::channel(16);

        // Start the global resource monitor
        resource_monitor::start_global_resource_monitor(
            kernel_sessions.clone(),
            resource_config,
            resource_interval_update_rx,
            shared_resource_interval.clone(),
            shared_include_children.clone(),
        );

        let mcp = crate::mcp::McpState::new(kernel_sessions.clone(), idle_nudge_tx.clone());

        Server {
            token,
            mcp,
            started_time: std::time::Instant::now(),
            server_id,
            marker: PhantomData,
            kernel_sessions,
            client_sessions: Arc::new(RwLock::new(vec![])),
            reserved_ports: Arc::new(RwLock::new(vec![])),
            idle_nudge_tx,
            idle_shutdown_hours: shared_idle_hours,
            log_level,
            idle_config_update_tx,
            resource_sample_interval_ms: shared_resource_interval,
            resource_interval_update_tx,
            resource_include_children: shared_include_children,
            uses_named_pipes,
        }
    }

    #[cfg(not(any(unix, windows)))]
    pub fn new(
        server_id: String,
        token: Option<String>,
        idle_shutdown_hours: Option<u16>,
        log_level: Option<String>,
        _uses_domain_sockets: bool,
        resource_config: ResourceMonitorConfig,
    ) -> Self {
        // Create the list of kernel sessions we'll use throughout the server lifetime
        let kernel_sessions = Arc::new(RwLock::new(vec![]));

        // Create a shared, thread-safe storage for the idle_shutdown_hours setting
        let shared_idle_hours = Arc::new(RwLock::new(idle_shutdown_hours));

        // Create channels for idle nudging and configuration updates
        let (idle_nudge_tx, idle_nudge_rx) = mpsc::channel(256);
        let (idle_config_update_tx, idle_config_update_rx) = mpsc::channel(16);

        // Start the idle poll task
        Self::idle_poll_task(
            kernel_sessions.clone(),
            idle_nudge_rx,
            shared_idle_hours.clone(),
            idle_config_update_rx,
        );

        // Create shared storage and channel for resource sampling interval
        let shared_resource_interval = Arc::new(RwLock::new(resource_config.sample_interval_ms));
        let shared_include_children = Arc::new(RwLock::new(resource_config.include_children));
        let (resource_interval_update_tx, resource_interval_update_rx) = mpsc::channel(16);

        // Start the global resource monitor
        resource_monitor::start_global_resource_monitor(
            kernel_sessions.clone(),
            resource_config,
            resource_interval_update_rx,
            shared_resource_interval.clone(),
            shared_include_children.clone(),
        );

        let mcp = crate::mcp::McpState::new(kernel_sessions.clone(), idle_nudge_tx.clone());

        Server {
            token,
            mcp,
            started_time: std::time::Instant::now(),
            server_id,
            marker: PhantomData,
            kernel_sessions,
            client_sessions: Arc::new(RwLock::new(vec![])),
            reserved_ports: Arc::new(RwLock::new(vec![])),
            idle_nudge_tx,
            idle_shutdown_hours: shared_idle_hours,
            log_level,
            idle_config_update_tx,
            resource_sample_interval_ms: shared_resource_interval,
            resource_interval_update_tx,
            resource_include_children: shared_include_children,
        }
    }

    /// Starts the idle poll task.
    ///
    /// This task runs in the background and periodically checks for idle
    /// sessions at a configurable interval.
    ///
    /// Note that we run this task even if the user has not specified an idle
    /// shutdown time; we do this to simplify the logic around idle nudges.
    ///
    /// # Arguments
    ///
    /// - `all_sessions`: A reference to the list of all kernel sessions.
    /// - `idle_nudge_rx`: A receiver for idle nudges. A nudge can optionally
    ///    include the process ID of the client that is sending the nudge.
    /// - `idle_shutdown_hours`: The number of hours of inactivity before the
    ///    server shuts down. If None, the server will not shut down due to
    ///    inactivity.
    /// - `idle_config_update_rx`: A receiver for idle configuration updates.
    fn idle_poll_task(
        all_sessions: Arc<RwLock<Vec<KernelSession>>>,
        mut idle_nudge_rx: mpsc::Receiver<Option<u32>>,
        idle_shutdown_hours: Arc<RwLock<Option<u16>>>,
        mut idle_config_update_rx: mpsc::Receiver<Option<u16>>,
    ) {
        tokio::spawn(suspend::policy::idle_suspend_task(all_sessions.clone()));
        tokio::spawn(async move {
            // Mark the start time of the idle poll task
            let start_time = std::time::Instant::now();

            // Get the initial value of idle_shutdown_hours
            let mut current_idle_shutdown_hours = { *idle_shutdown_hours.read().unwrap() };

            // Create the interval for the idle poll task.
            let mut duration = match current_idle_shutdown_hours {
                Some(hours) => match hours {
                    0 => {
                        // Zero hours would create a busy loop, so if 0 is
                        // specified, check every 30 seconds
                        log::info!("Server set to shut down after 30 seconds of inactivity");
                        tokio::time::Duration::from_secs(30)
                    }
                    _ => {
                        // Set an interval for the specified number of hours.
                        log::info!(
                            "Server set to shut down after {} hours of inactivity",
                            hours
                        );
                        tokio::time::Duration::from_secs((hours as u64) * 3600)
                    }
                },
                None => {
                    // If no idle shutdown hours are specified, default to a week
                    log::debug!("idle_shutdown_hours not specified; the server will not shut down due to inactivity");
                    tokio::time::Duration::from_secs(168 * 3600)
                }
            };
            let mut interval = tokio::time::interval(duration);

            // Set the missed tick behavior to delay, which ensures that each tick
            // is at least the specified duration apart, even if the task is delayed.
            // The default is Burst, which causes a flurry of ticks to be sent after
            // e.g. wakeup from sleep.
            interval.set_missed_tick_behavior(MissedTickBehavior::Delay);

            // Consume the first tick immediately (tokio intervals start at 0)
            interval.tick().await;

            let mut client_pid = 0;

            // For the no-client grace: when a client was last alive or connected
            let mut grace_tick = tokio::time::interval(tokio::time::Duration::from_secs(1));
            grace_tick.set_missed_tick_behavior(MissedTickBehavior::Delay);
            let mut client_seen = std::time::Instant::now();

            loop {
                // Wait for either the interval to expire, an idle nudge, or a configuration update
                tokio::select! {
                    _ = interval.tick() => {
                        // If no idle shutdown hours are specified, skip the check
                        if current_idle_shutdown_hours.is_none() {
                            continue;
                        }

                        // Check wall clock time; if we haven't yet passed the duration of the idle
                        // timeout, skip the check. This should not be necessary since we consumed
                        // the first tick already, but we've seen some cases where the interval
                        // ticks _twice_ after being created. If this happens the server will shut
                        // down immediately after starting since it has no sessions running.
                        let elapsed = std::time::Instant::now().duration_since(start_time);
                        if elapsed < duration {
                            log::trace!("Skipping idle check; elapsed time is {:?} but idle timeout is {:?}", elapsed, duration);
                            continue;
                        }

                        // If we have a positive client PID, check to see if the
                        // process is still running. If it is, skip the idle check.
                        if client_pid > 1 {
                            if process_control::is_running(client_pid) {
                                log::info!("Skipping idle check; client process {} still running.", client_pid);
                                continue;
                            }
                            else {
                                log::info!("Client process {} is no longer running.", client_pid);
                                client_pid = 0;
                            }
                        }
                        Server::<C>::check_idle_sessions(&all_sessions, SuspendReason::Idle).await;
                    }
                    _ = grace_tick.tick() => {
                        let client_alive = client_pid > 1 && process_control::is_running(client_pid);
                        let sessions = { all_sessions.read().unwrap().clone() };
                        let settings = suspend::policy::settings();
                        let grace = settings.no_client_grace;
                        if client_alive
                            || grace.is_zero()
                            || suspend::store().is_none()
                            || !Self::unattended(&sessions).await
                            // Sessions are suspended one by one as they become idle
                            || (!settings.idle_suspend.is_zero()
                                && suspend::policy::any_running(&sessions).await)
                        {
                            client_seen = std::time::Instant::now();
                            continue;
                        }
                        if client_seen.elapsed() >= grace {
                            log::info!("No client for {:?}; shutting down as if idle", grace);
                            client_seen = std::time::Instant::now();
                            Server::<C>::check_idle_sessions(&all_sessions, SuspendReason::Shutdown).await;
                        }
                    }
                    new_client_pid = idle_nudge_rx.recv() => {
                        log::trace!("Received an idle nudge; resetting interval");
                        if let Some(Some(pid)) = new_client_pid {
                            // If a client PID is provided, update the client PID
                            if pid != client_pid {
                                if client_pid == 0 {
                                    log::info!("Heartbeat now tracking client: {}", pid);
                                } else {
                                    log::info!("Heartbeat tracking switched to new client: {} => {}", client_pid, pid);
                                }
                                client_pid = pid;
                            }
                        }
                        // Received an idle nudge; reset the interval
                        interval.reset();
                    }
                    Some(new_idle_hours) = idle_config_update_rx.recv() => {
                        // Received a configuration update
                        log::info!("Updating idle shutdown hours to {:?}", new_idle_hours);
                        current_idle_shutdown_hours = new_idle_hours;

                        // Update the interval duration
                        duration = match current_idle_shutdown_hours {
                            Some(hours) => match hours {
                                0 => tokio::time::Duration::from_secs(30),
                                _ => tokio::time::Duration::from_secs((hours as u64) * 3600),
                            },
                            None => tokio::time::Duration::from_secs(168 * 3600),
                        };

                        // Create a new interval with the updated duration
                        interval = tokio::time::interval(duration);
                        interval.set_missed_tick_behavior(MissedTickBehavior::Delay);

                        // Consume the first tick immediately
                        interval.tick().await;
                    }
                }
            }
        });
    }

    /// Check for idle sessions.
    ///
    /// If all sessions are idle and disconnected, shut the server down,
    /// suspending sessions for `reason` if the shutdown action is to suspend.
    async fn check_idle_sessions(
        all_sessions: &Arc<RwLock<Vec<KernelSession>>>,
        reason: SuspendReason,
    ) {
        let sessions = { all_sessions.read().unwrap().clone() };
        log::debug!(
            "Idle timeout: checking for idle sessions ({} to check)",
            sessions.len()
        );

        // Check to see if all sessions are idle and disconnected.
        for session in sessions.iter() {
            let state = session.state.read().await;
            if matches!(
                state.status,
                models::Status::Busy | models::Status::Suspending
            ) {
                log::debug!(
                    "Session {} is in busy state; server is not idle",
                    session.connection.session_id
                );
                return;
            }
            if state
                .restore
                .as_ref()
                .is_some_and(|r| r.state == models::RestoreProgressState::Preparing)
            {
                log::debug!(
                    "Session {} is resuming; server is not idle",
                    session.connection.session_id
                );
                return;
            }
            if state.connected {
                log::debug!(
                    "Session {} has an active connection; server is not idle",
                    session.connection.session_id
                );
                return;
            }
        }

        log::info!("All sessions are idle and disconnected; shutting down");
        tokio::spawn(suspend::policy::shutdown_and_exit(
            all_sessions.clone(),
            suspend::policy::shutdown_suspend(reason),
            true,
        ));
    }

    /// Whether no session is connected.
    async fn unattended(sessions: &Vec<KernelSession>) -> bool {
        for session in sessions {
            if session.state.read().await.connected {
                return false;
            }
        }
        true
    }

    /// Look up a kernel session by its session ID.
    ///
    /// # Arguments
    ///
    /// - `session_id`: The session ID to look up.
    ///
    /// # Returns
    ///
    /// The kernel session with the given session ID, or None if no such session
    /// exists.
    fn find_session(&self, session_id: String) -> Option<KernelSession> {
        let kernel_sessions = self.kernel_sessions.read().unwrap();
        let kernel_session = match kernel_sessions
            .iter()
            .find(|s| s.connection.session_id == session_id)
        {
            Some(s) => s,
            None => return None,
        };
        Some(kernel_session.clone())
    }

    /// A suspended session this server has no entry for, from the store.
    /// Apply the suspend settings in `config`, or change nothing if any is
    /// invalid.
    fn set_suspend_configuration(
        config: &models::ServerConfiguration,
    ) -> Result<(), models::Error> {
        let invalid = |message: &str| models::Error {
            code: "400".to_string(),
            message: message.to_string(),
            details: None,
        };
        let needs_store = config.shutdown_action == Some(models::ShutdownAction::Suspend)
            || config.suspend_max_bytes.is_some()
            || config.suspend_dir.is_some()
            || config.suspend_expire_days.is_some()
            || config.suspend_unserializable.is_some();
        if needs_store && suspend::store().is_none() {
            return Err(SuspendError::Disabled.to_model());
        }
        let max_bytes = config
            .suspend_max_bytes
            .map(u64::try_from)
            .transpose()
            .map_err(|_| invalid("suspend_max_bytes must be non-negative"))?;
        let expire_days = config
            .suspend_expire_days
            .map(u32::try_from)
            .transpose()
            .map_err(|_| invalid("suspend_expire_days must be non-negative"))?;
        let grace = config
            .no_client_grace_seconds
            .map(u64::try_from)
            .transpose()
            .map_err(|_| invalid("no_client_grace_seconds must be non-negative"))?;
        let idle_suspend = config
            .idle_suspend_seconds
            .map(u64::try_from)
            .transpose()
            .map_err(|_| invalid("idle_suspend_seconds must be non-negative"))?;
        if let Some(dir) = &config.suspend_dir {
            suspend::relocate(PathBuf::from(dir)).map_err(|e| e.to_model())?;
        }

        if let (Some(store), Some(max_bytes)) = (suspend::store(), max_bytes) {
            store.set_max_bytes(max_bytes);
        }
        suspend::policy::update_settings(|s| {
            if let Some(action) = config.shutdown_action {
                s.shutdown_action = action;
            }
            if let Some(action) = config.suspend_unserializable {
                s.unserializable = action;
            }
            if let Some(days) = expire_days {
                s.expire_days = days;
            }
            if let Some(secs) = grace {
                s.no_client_grace = std::time::Duration::from_secs(secs);
            }
            if let Some(secs) = idle_suspend {
                s.idle_suspend = std::time::Duration::from_secs(secs);
            }
            if let Some(action) = config.idle_suspend_blocked {
                s.idle_suspend_blocked = action;
            }
        });
        Ok(())
    }

    /// Forget the suspended sessions whose snapshots are not in the store,
    /// as after the store moves.
    async fn forget_unstored_suspended(&self) {
        let sessions = self.kernel_sessions.read().unwrap().clone();
        for session in sessions {
            let id = session.connection.session_id.clone();
            if session.state.read().await.status != models::Status::Suspended
                || Self::stored_session(&id).is_some()
            {
                continue;
            }
            log::info!(
                "[session {}] Forgetting: its snapshot is not in the suspend store",
                id
            );
            kernel_session::job_object::release_session_job(&id);
            self.mcp.drop_caller_service(&id).await;
            self.kernel_sessions
                .write()
                .unwrap()
                .retain(|s| s.connection.session_id != id);
        }
    }

    fn stored_session(session_id: &str) -> Option<models::ActiveSession> {
        let record = suspend::store()?.load(session_id).ok()?;
        Some(suspend::restore::active_session(&record))
    }

    /// Delete a suspended session's snapshot.
    fn delete_snapshot(session_id: &str) -> Result<(), SuspendError> {
        let store = suspend::store().ok_or(SuspendError::Disabled)?;
        let record = store.load(session_id)?;
        if record.state != RecordState::Suspended {
            return Err(SuspendError::InvalidState(format!(
                "The session is {:?}",
                record.state
            )));
        }
        store.acquire(session_id)?;
        store.delete(session_id)?;
        Ok(())
    }

    /// Give a suspended record to another workspace (store spec 11).
    fn reassign_record(
        session_id: &str,
        req: &models::ReassignSession,
    ) -> Result<suspend::store::SessionRecord, SuspendError> {
        let store = suspend::store().ok_or(SuspendError::Disabled)?;
        let not_suspended = || SuspendError::InvalidState("The session is not suspended".into());
        if store.load(session_id)?.state != RecordState::Suspended || store.holds(session_id) {
            return Err(not_suspended());
        }
        store.acquire(session_id).map_err(|e| match e {
            suspend::store::StoreError::InUse { .. } => not_suspended(),
            e => e.into(),
        })?;
        let result = match store.load(session_id) {
            Ok(r) if r.state == RecordState::Suspended => store
                .update(session_id, |r| {
                    r.workspace_id = req.workspace_key.clone();
                    r.instance_id = store.instance_id.clone();
                    if let Some(metadata) = &req.client_metadata {
                        r.client_metadata = Some(metadata.clone());
                    }
                })
                .map_err(SuspendError::from),
            Ok(_) => Err(not_suspended()),
            Err(e) => Err(e.into()),
        };
        store.release(session_id);
        result
    }

    /// Replace a stored record's client metadata, taking its lock unless this
    /// server holds it already.
    fn update_record_metadata(
        session_id: &str,
        metadata: &serde_json::Value,
    ) -> Result<suspend::store::SessionRecord, SuspendError> {
        let store = suspend::store().ok_or(SuspendError::Disabled)?;
        let held = store.holds(session_id);
        store.acquire(session_id).map_err(|e| match e {
            suspend::store::StoreError::InUse { .. } => {
                SuspendError::InvalidState("Another server is using the session".into())
            }
            e => e.into(),
        })?;
        let result = store
            .update(session_id, |r| r.client_metadata = Some(metadata.clone()))
            .map_err(SuspendError::from);
        if !held {
            store.release(session_id);
        }
        result
    }

    /// Start a fresh kernel for a session this server suspended, deleting its
    /// snapshot. The session keeps its ID and websocket channels.
    async fn restart_suspended(
        &self,
        session: KernelSession,
        working_dir: Option<String>,
        env: Option<Vec<models::VarAction>>,
    ) -> Result<(), models::StartupError> {
        let id = session.connection.session_id.clone();
        if suspend::store().is_some_and(|s| s.load(&id).is_ok()) {
            Self::delete_snapshot(&id).map_err(|e| Self::suspended_error(&e.to_string()))?;
        }
        let mut model = session.model.clone();
        {
            let mut state = session.state.write().await;
            state.suspend_info = None;
            model.working_directory = working_dir.unwrap_or(state.working_directory.clone());
            model.client_metadata = state.client_metadata.clone();
        }
        if let Some(env) = env {
            model.env = env;
        }
        let session = session
            .relaunch(model)
            .await
            .map_err(|e| Self::suspended_error(&e.to_string()))?;
        {
            let mut sessions = self.kernel_sessions.write().unwrap();
            sessions.retain(|s| s.connection.session_id != id);
            sessions.push(session.clone());
        }
        session.start().await.map(|_| ())
    }

    fn suspended_error(message: &str) -> models::StartupError {
        models::StartupError {
            exit_code: None,
            output: None,
            error: SuspendError::InvalidState(message.to_string()).to_model(),
        }
    }

    /// Validate the bearer token in the context.
    ///
    /// # Arguments
    /// - `context`: The context to validate.
    ///
    /// # Returns
    ///
    /// True if the token is valid or not required, false otherwise. The server
    /// can be run in no-auth mode by using the `--token none` option.
    fn validate_token<D: Has<Option<AuthData>>>(&self, context: &D) -> bool {
        // Validate the bearer token
        if let Some(token) = &self.token {
            let auth_data = context.get();
            let data = match auth_data {
                Some(data) => data,
                None => {
                    log::warn!(
                        "Rejecting request with no authentication data; expected Bearer token"
                    );
                    return false;
                }
            };
            match data {
                AuthData::Bearer(bearer) => {
                    if bearer != token {
                        log::warn!(
                            "Rejecting request; invalid Bearer token '{}' supplied",
                            bearer
                        );
                        return false;
                    }
                }
                _ => {
                    log::warn!("Rejecting request; expected Bearer token, got {:?}", data);
                    return false;
                }
            }
        }

        // If we got here, the token is valid or not required
        return true;
    }
}

#[async_trait]
impl<C> Api<C> for Server<C>
where
    C: Has<XSpanIdString> + Has<Option<AuthData>> + Send + Sync,
{
    /// Get session details
    async fn get_session(
        &self,
        session_id: String,
        context: &C,
    ) -> Result<GetSessionResponse, ApiError> {
        let ctx_span: &dyn Has<XSpanIdString> = context;
        info!(
            "get_session(\"{}\") - X-Span-ID: {:?}",
            session_id,
            ctx_span.get().0.clone(),
        );
        let session = match self.find_session(session_id.clone()) {
            Some(kernel_session) => kernel_session,
            None => {
                return Ok(match Self::stored_session(&session_id) {
                    Some(session) => GetSessionResponse::SessionDetails(session),
                    None => GetSessionResponse::SessionNotFound,
                });
            }
        };
        return Ok(GetSessionResponse::SessionDetails(
            session.as_active_session().await,
        ));
    }

    async fn get_session_history(
        &self,
        session_id: String,
        context: &C,
    ) -> Result<GetSessionHistoryResponse, ApiError> {
        let ctx_span: &dyn Has<XSpanIdString> = context;
        info!(
            "get_session_history(\"{}\") - X-Span-ID: {:?}",
            session_id,
            ctx_span.get().0.clone(),
        );

        if !self.validate_token(context) {
            return Ok(GetSessionHistoryResponse::Unauthorized);
        }

        let Some(session) = self.find_session(session_id) else {
            return Ok(GetSessionHistoryResponse::SessionNotFound);
        };
        let history = session.state.read().await.history.entries();
        Ok(GetSessionHistoryResponse::ExecutionHistory(history))
    }

    /// List active sessions
    async fn list_sessions(&self, context: &C) -> Result<ListSessionsResponse, ApiError> {
        let ctx_span: &dyn Has<XSpanIdString> = context;
        info!("list_sessions - X-Span-ID: {:?}", ctx_span.get().0.clone(),);

        // Make a copy of the active session list to avoid holding the lock
        let sessions = {
            let sessions = self.kernel_sessions.read().unwrap();
            sessions.clone()
        };

        // Create a list of session metadata
        let mut result: Vec<models::ActiveSession> = Vec::new();
        for s in sessions.iter() {
            result.push(s.as_active_session().await);
        }
        // Suspended sessions this server has no entry for
        if let Some(store) = suspend::store() {
            for record in store.list() {
                if !sessions
                    .iter()
                    .any(|s| s.connection.session_id == record.session_id)
                {
                    result.push(suspend::restore::active_session(&record));
                }
            }
        }
        let session_list = models::SessionList {
            total: result.len() as i32,
            sessions: result.clone(),
        };
        Ok(ListSessionsResponse::ListOfActiveSessions(session_list))
    }

    /// Create a new session

    async fn new_session(
        &self,
        session: models::NewSession,
        context: &C,
    ) -> Result<NewSessionResponse, ApiError> {
        {
            let ctx_span: &dyn Has<XSpanIdString> = context;
            info!(
                "new_session(\"{}\") - X-Span-ID: {:?}",
                session.session_id,
                ctx_span.get().0.clone(),
            );

            // Token validation
            if !self.validate_token(context) {
                return Ok(NewSessionResponse::Unauthorized);
            }

            // Validate argv - it's okay for it to be empty (it is for adopted
            // sessions), but if it is not, validate that the first element is a
            // valid kernel path.
            if !session.argv.is_empty() {
                // Check if the kernel path exists as a file or can be found in PATH
                let kernel_path = &session.argv[0];
                let kernel_exists = if std::path::Path::new(kernel_path).is_absolute() {
                    // If it's an absolute path, check if the file exists
                    let path = std::path::Path::new(kernel_path);
                    path.exists() && path.is_file()
                } else {
                    // If it's a relative path, check if it can be found in PATH
                    env::var("PATH")
                        .map(|path| env::split_paths(&path).collect::<Vec<_>>())
                        .unwrap_or_default()
                        .into_iter()
                        .any(|dir| {
                            let full_path = dir.join(kernel_path);
                            if full_path.exists() && full_path.is_file() {
                                return true;
                            }

                            // On Windows, also try with .exe extension
                            #[cfg(windows)]
                            {
                                let exe_path = dir.join(format!("{}.exe", kernel_path));
                                if exe_path.exists() && exe_path.is_file() {
                                    return true;
                                }
                            }

                            false
                        })
                };

                if !kernel_exists {
                    let error = KSError::KernelPathNotFound(kernel_path.clone());
                    error.log();
                    return Ok(NewSessionResponse::InvalidRequest(error.to_json(None)));
                }
            }

            // Check to see if the session already exists, dropping the read
            // lock afterwards.
            let sessions = self.kernel_sessions.read().unwrap();
            for s in sessions.iter() {
                if s.connection.session_id == session.session_id {
                    let error = KSError::SessionExists(session.session_id.clone());
                    error.log();
                    return Ok(NewSessionResponse::InvalidRequest(error.to_json(None)));
                }
            }
            if Self::stored_session(&session.session_id).is_some() {
                let error = KSError::SessionExists(session.session_id.clone());
                error.log();
                return Ok(NewSessionResponse::InvalidRequest(error.to_json(None)));
            }
        }

        let new_session_id = session.session_id.clone();
        let session_id = NewSession200Response {
            session_id: new_session_id.clone(),
        };

        // Generate a key for the session
        let key_bytes = rand::Rng::gen::<[u8; 16]>(&mut rand::thread_rng());
        let key = hex::encode(key_bytes);

        // Create log file path which may be needed in argv
        let temp_dir = env::temp_dir();
        let mut log_file_name = std::ffi::OsString::from("kernel_log_");
        log_file_name.push(new_session_id.clone());
        log_file_name.push(".txt");
        let log_path: PathBuf = temp_dir.join(log_file_name);

        log::debug!(
            "Created log file for session {} at {:?}",
            new_session_id.clone(),
            log_path
        );

        let session = models::NewSession {
            session_id: session_id.session_id.clone(),
            session_mode: session.session_mode.clone(),
            argv: session.argv,
            display_name: session.display_name.clone(),
            language: session.language.clone(),
            working_directory: session.working_directory.clone(),
            input_prompt: session.input_prompt.clone(),
            continuation_prompt: session.continuation_prompt.clone(),
            username: session.username.clone(),
            env: session.env.clone(),
            startup_environment: session.startup_environment.clone(),
            startup_environment_arg: session.startup_environment_arg.clone(),
            interrupt_mode: session.interrupt_mode.clone(),
            connection_timeout: session.connection_timeout.clone(),
            protocol_version: session.protocol_version.clone(),
            notebook_uri: session.notebook_uri.clone(),
            workspace_id: session.workspace_id.clone(),
            client_metadata: session.client_metadata.clone(),
            workspace_key: session.workspace_key.clone(),
        };

        let sessions = self.kernel_sessions.clone();

        let kernel_session = match KernelSession::new(
            session,
            key,
            self.idle_nudge_tx.clone(),
            self.reserved_ports.clone(),
            Arc::downgrade(&self.mcp),
        )
        .await
        {
            Ok(kernel_session) => kernel_session,
            Err(e) => {
                let error = KSError::SessionCreateFailed(
                    new_session_id.clone(),
                    anyhow!("Kernel session couldn't be established: {}", e),
                );
                return Ok(NewSessionResponse::InvalidRequest(error.to_json(None)));
            }
        };

        if let Some(workspace_id) = kernel_session.model.workspace_id.as_deref() {
            log::info!(
                "Session '{}' belongs to MCP workspace '{}'",
                new_session_id,
                workspace_id
            );
        }

        let mut sessions = sessions.write().unwrap();
        sessions.push(kernel_session);
        Ok(NewSessionResponse::TheSessionID(session_id))
    }

    /// Adopt a session
    async fn adopt_session(
        &self,
        session_id: String,
        connection_info: ConnectionInfo,
        context: &C,
    ) -> Result<AdoptSessionResponse, ApiError> {
        let ctx_span: &dyn Has<XSpanIdString> = context;
        info!(
            "adopt_session(\"{}\") - X-Span-ID: {:?}",
            session_id,
            ctx_span.get().0.clone(),
        );

        // Token validation
        if !self.validate_token(context) {
            return Ok(AdoptSessionResponse::Unauthorized);
        }

        // Find the session with the given ID
        let kernel_session = match self.find_session(session_id.clone()) {
            Some(kernel_session) => kernel_session,
            None => {
                return Ok(AdoptSessionResponse::SessionNotFound);
            }
        };

        // Create the connection file from the connection info
        let connection_file = ConnectionFile::from_info(connection_info.clone());

        suspend::policy::on_start(&kernel_session.state).await;

        // Attempt to connect to the new session
        let result = kernel_session.connect(connection_file).await;
        match result {
            Ok(v) => Ok(AdoptSessionResponse::Adopted(v)),
            Err(error) => {
                error.log();
                Ok(AdoptSessionResponse::AdoptionFailed(error.to_json(None)))
            }
        }
    }

    /// Delete a session
    async fn delete_session(
        &self,
        session_id: String,
        context: &C,
    ) -> Result<DeleteSessionResponse, ApiError> {
        let ctx_span: &dyn Has<XSpanIdString> = context;
        info!(
            "delete_session(\"{}\") - X-Span-ID: {:?}",
            session_id,
            ctx_span.get().0.clone(),
        );

        // Token validation
        if !self.validate_token(context) {
            return Ok(DeleteSessionResponse::Unauthorized);
        }

        // Find the session with the given ID
        let kernel_session = self.find_session(session_id.clone());
        let status = match &kernel_session {
            Some(s) => s.state.read().await.status,
            None if Self::stored_session(&session_id).is_some() => models::Status::Suspended,
            None => return Ok(DeleteSessionResponse::SessionNotFound),
        };

        // A suspended session's snapshot goes with it, unless it was resumed
        // elsewhere and is gone already
        if status == models::Status::Suspended
            && suspend::store().is_some_and(|s| s.load(&session_id).is_ok())
        {
            if let Err(e) = Self::delete_snapshot(&session_id) {
                return Ok(DeleteSessionResponse::FailedToDeleteSession(e.to_model()));
            }
            if kernel_session.is_none() {
                return Ok(DeleteSessionResponse::SessionDeleted(
                    serde_json::Value::Null,
                ));
            }
        }

        // Ensure the session is not running
        if !matches!(status, models::Status::Exited | models::Status::Suspended) {
            let error = KSError::SessionRunning(session_id.clone());
            error.log();
            return Ok(DeleteSessionResponse::FailedToDeleteSession(
                error.to_json(None),
            ));
        }

        // Release the job object used to track this session's processes
        kernel_session::job_object::release_session_job(&session_id);

        // Forget the MCP endpoint of any client that ran inside the session
        self.mcp.drop_caller_service(&session_id).await;

        // Ensure we get a write lock on the kernel sessions for the duration of
        // this function
        let mut sessions = self.kernel_sessions.write().unwrap();

        // Find the index of the session with the given ID
        let index = {
            sessions
                .iter()
                .position(|s| s.connection.session_id == session_id)
        };

        // Not likely since we just found it above, but be threadsafe!
        if index.is_none() {
            return Ok(DeleteSessionResponse::SessionNotFound);
        }

        // Remove the session from the list
        sessions.remove(index.unwrap());

        // Clean up any domain sockets associated with this session
        self.cleanup_session_domain_sockets(&session_id);

        Ok(DeleteSessionResponse::SessionDeleted(
            serde_json::Value::Null,
        ))
    }

    async fn channels_upgrade(
        &self,
        session_id: String,
        context: &C,
    ) -> Result<ChannelsUpgradeResponse, ApiError> {
        info!("upgrade to websocket: {}", session_id);

        // Token validation
        if !self.validate_token(context) {
            log::warn!(
                "channels_upgrade: token validation failed for session {}",
                session_id
            );
            return Ok(ChannelsUpgradeResponse::Unauthorized);
        }

        // Validate the session exists
        {
            let kernel_sessions = self.kernel_sessions.read().unwrap();
            if kernel_sessions
                .iter()
                .find(|s| s.connection.session_id == session_id)
                .is_none()
            {
                let err = KSError::SessionNotFound(session_id.clone());
                err.log();
                log::warn!("channels_upgrade: session not found: {}", session_id);
                return Ok(ChannelsUpgradeResponse::SessionNotFound);
            }
        }
        #[cfg(unix)]
        {
            if self.uses_domain_sockets {
                log::info!(
                    "channels_upgrade: using domain sockets for session {}",
                    session_id
                );
                // For Unix domain sockets, create a new socket and return its path
                return self.create_domain_socket_channel(session_id).await;
            }
        }

        #[cfg(windows)]
        {
            if self.uses_named_pipes {
                log::info!(
                    "channels_upgrade: using named pipes for session {}",
                    session_id
                );
                // For Windows named pipes, create a new pipe and return its path
                return self.create_named_pipe_channel(session_id).await;
            }
        }

        log::info!(
            "channels_upgrade: using WebSocket upgrade for session {}",
            session_id
        );
        // For TCP connections, use the normal WebSocket upgrade response
        Ok(ChannelsUpgradeResponse::UpgradedConnection(
            session_id.clone(),
        ))
    }

    async fn connection_info(
        &self,
        session_id: String,
        context: &C,
    ) -> Result<ConnectionInfoResponse, ApiError> {
        let ctx_span: &dyn Has<XSpanIdString> = context;
        info!(
            "connection_info(\"{}\") - X-Span-ID: {:?}",
            session_id,
            ctx_span.get().0.clone(),
        );

        // Token validation
        if !self.validate_token(context) {
            return Ok(ConnectionInfoResponse::Unauthorized);
        }

        // Get the kernel session with the given ID
        let kernel_session = match self.find_session(session_id.clone()) {
            Some(kernel_session) => kernel_session,
            None => {
                return Ok(ConnectionInfoResponse::SessionNotFound);
            }
        };

        // Return the connection info
        match kernel_session.ensure_connection_file().await {
            Ok(conn_file) => Ok(ConnectionInfoResponse::ConnectionInfo(
                conn_file.info.clone(),
            )),
            Err(e) => {
                let error = KSError::NoConnectionInfo(session_id.clone(), e);
                error.log();
                Ok(ConnectionInfoResponse::Failed(error.to_json(None)))
            }
        }
    }

    async fn kill_session(
        &self,
        session_id: String,
        context: &C,
    ) -> Result<KillSessionResponse, ApiError> {
        let ctx_span: &dyn Has<XSpanIdString> = context;
        info!(
            "kill_session(\"{}\") - X-Span-ID: {:?}",
            session_id,
            ctx_span.get().0.clone(),
        );
        // Token validation
        if !self.validate_token(context) {
            return Ok(KillSessionResponse::Unauthorized);
        }

        // Get the kernel session with the given ID
        let kernel_session = match self.find_session(session_id.clone()) {
            Some(kernel_session) => kernel_session,
            None => {
                return Ok(KillSessionResponse::SessionNotFound);
            }
        };

        // Ensure that the kernel hasn't already exited
        let status = {
            let state = kernel_session.state.read().await;
            state.status.clone()
        };
        if matches!(status, models::Status::Exited | models::Status::Suspended) {
            let err = KSError::SessionNotRunning(session_id.clone());
            err.log();
            return Ok(KillSessionResponse::KillFailed(err.to_json(None)));
        }

        // Clear the execution queue and get the process ID
        let pid = {
            let mut state = kernel_session.state.write().await;
            state.execution_queue.clear();
            state.process_id
        };
        match pid {
            Some(pid) => {
                // Kill the process
                if process_control::terminate(pid) {
                    // Clean up any domain sockets associated with this session
                    self.cleanup_session_domain_sockets(&session_id);
                    Ok(KillSessionResponse::Killed(serde_json::Value::Null))
                } else {
                    let err = KSError::ProcessNotFound(pid, session_id.clone());
                    err.log();
                    Ok(KillSessionResponse::KillFailed(err.to_json(Some(
                        String::from("Failed to send kill signal to process"),
                    ))))
                }
            }
            None => {
                // This could happen if it's an adopted session (for which we don't have a process
                // ID)
                let err = KSError::NoProcess(session_id.clone());
                err.log();
                Ok(KillSessionResponse::KillFailed(err.to_json(None)))
            }
        }
    }

    async fn start_session(
        &self,
        session_id: String,
        context: &C,
    ) -> Result<StartSessionResponse, ApiError> {
        let ctx_span: &dyn Has<XSpanIdString> = context;
        info!(
            "start_session(\"{}\") - X-Span-ID: {:?}",
            session_id,
            ctx_span.get().0.clone(),
        );

        // Token validation
        if !self.validate_token(context) {
            return Ok(StartSessionResponse::Unauthorized);
        }

        // Find the kernel session with the given ID
        let kernel_session = match self.find_session(session_id.clone()) {
            Some(kernel_session) => kernel_session,
            None => return Ok(StartSessionResponse::SessionNotFound),
        };

        if kernel_session.state.read().await.status == models::Status::Suspended {
            return Ok(StartSessionResponse::StartFailed(Self::suspended_error(
                "The session is suspended; resume it instead",
            )));
        }

        suspend::policy::on_start(&kernel_session.state).await;

        // Attempt to start the kernel; blocks until the kernel sockets are
        // connected or a failure occurs
        match kernel_session.start().await {
            Ok(kernel_info) => Ok(StartSessionResponse::Started(kernel_info)),
            Err(e) => Ok(StartSessionResponse::StartFailed(e)),
        }
    }

    async fn execute_code(
        &self,
        session_id: String,
        execute_request: models::ExecuteRequest,
        context: &C,
    ) -> Result<ExecuteCodeResponse, ApiError> {
        let ctx_span: &dyn Has<XSpanIdString> = context;
        info!(
            "execute_code(\"{}\") - X-Span-ID: {:?}",
            session_id,
            ctx_span.get().0.clone(),
        );

        // Token validation
        if !self.validate_token(context) {
            return Ok(ExecuteCodeResponse::Unauthorized);
        }

        let kernel_session = match self.find_session(session_id.clone()) {
            Some(kernel_session) => kernel_session,
            None => {
                return Ok(ExecuteCodeResponse::SessionNotFound);
            }
        };

        let options = ExecuteOptions {
            code: execute_request.code.clone(),
            silent: execute_request.silent.unwrap_or(false),
            store_history: execute_request.store_history.unwrap_or(true),
            stop_on_error: execute_request.stop_on_error.unwrap_or(true),
            timeout: execute_request
                .timeout_seconds
                .filter(|&s| s > 0)
                .map(|s| std::time::Duration::from_secs(s as u64)),
            attribution: None,
            cancel: None,
            stream_tx: None,
        };

        match kernel_session.execute_collect(options).await {
            Ok(reply) => Ok(ExecuteCodeResponse::ExecutionCompleted(reply)),
            Err(ExecuteError::NotReady(message)) => {
                Ok(ExecuteCodeResponse::InvalidRequest(models::Error {
                    code: "session_not_ready".to_string(),
                    message,
                    details: None,
                }))
            }
            Err(ExecuteError::SendFailed(message)) => {
                Ok(ExecuteCodeResponse::InvalidRequest(models::Error {
                    code: "send_failed".to_string(),
                    message: format!("Failed to send execute request to kernel: {}", message),
                    details: None,
                }))
            }
            Err(ExecuteError::Timeout) => {
                Ok(ExecuteCodeResponse::ExecutionTimedOut(models::Error {
                    code: "timeout".to_string(),
                    message: format!(
                        "Execution timed out after {} seconds",
                        execute_request.timeout_seconds.unwrap_or(0)
                    ),
                    details: None,
                }))
            }
            Err(ExecuteError::ChannelClosed) => {
                Ok(ExecuteCodeResponse::InvalidRequest(models::Error {
                    code: "channel_closed".to_string(),
                    message: "Kernel message channel closed unexpectedly".to_string(),
                    details: None,
                }))
            }
            Err(ExecuteError::Cancelled) => unreachable!("REST executions are never cancelled"),
        }
    }

    async fn interrupt_session(
        &self,
        session_id: String,
        context: &C,
    ) -> Result<InterruptSessionResponse, ApiError> {
        let ctx_span: &dyn Has<XSpanIdString> = context;
        info!(
            "interrupt_session(\"{}\") - X-Span-ID: {:?}",
            session_id,
            ctx_span.get().0.clone(),
        );

        // Token validation
        if !self.validate_token(context) {
            return Ok(InterruptSessionResponse::Unauthorized);
        }

        let kernel_session = match self.find_session(session_id.clone()) {
            Some(kernel_session) => kernel_session,
            None => {
                return Ok(InterruptSessionResponse::SessionNotFound);
            }
        };

        match kernel_session.interrupt().await {
            Ok(_) => Ok(InterruptSessionResponse::Interrupted(
                serde_json::Value::Null,
            )),
            Err(e) => {
                let error = KSError::SessionInterruptFailed(session_id, e);
                error.log();
                Ok(InterruptSessionResponse::InterruptFailed(
                    error.to_json(None),
                ))
            }
        }
    }

    async fn restart_session(
        &self,
        session_id: String,
        restart_session: Option<models::RestartSession>,
        context: &C,
    ) -> Result<RestartSessionResponse, ApiError> {
        let ctx_span: &dyn Has<XSpanIdString> = context;
        info!(
            "restart_session(\"{}\") - X-Span-ID: {:?}",
            session_id,
            ctx_span.get().0.clone(),
        );

        // Token validation
        if !self.validate_token(context) {
            return Ok(RestartSessionResponse::Unauthorized);
        }

        let session = match self.find_session(session_id.clone()) {
            Some(kernel_session) => kernel_session,
            None if Self::stored_session(&session_id).is_some() => {
                return Ok(RestartSessionResponse::RestartFailed(
                    Self::suspended_error(
                        "The session is suspended by another server; resume it first",
                    ),
                ));
            }
            None => {
                return Ok(RestartSessionResponse::SessionNotFound);
            }
        };

        let (status, restoring) = {
            let state = session.state.read().await;
            (state.status, state.restore.is_some())
        };
        if status == models::Status::Suspending {
            return Ok(RestartSessionResponse::RestartFailed(
                Self::suspended_error(
                    "The session is being suspended; cancel the suspend before restarting",
                ),
            ));
        }

        let working_dir = restart_session
            .as_ref()
            .and_then(|rs| rs.working_directory.as_ref())
            .filter(|dir| !dir.is_empty())
            .cloned();

        let env_vars = restart_session
            .as_ref()
            .and_then(|rs| rs.env.as_ref())
            .filter(|env| !env.is_empty())
            .cloned();

        // Before the kernel exits or its snapshot is deleted
        suspend::policy::on_start(&session.state).await;

        // Like a live restart, restarting a suspended or restoring session
        // discards its saved state
        let result = if status == models::Status::Suspended {
            self.restart_suspended(session, working_dir, env_vars).await
        } else {
            if restoring {
                session.restore_finished().await;
            }
            session.restart(working_dir, env_vars).await
        };
        match result {
            Ok(_) => Ok(RestartSessionResponse::Restarted(serde_json::Value::Null)),
            Err(e) => Ok(RestartSessionResponse::RestartFailed(e)),
        }
    }

    async fn suspend_session(
        &self,
        session_id: String,
        req: models::SuspendSession,
        context: &C,
    ) -> Result<SuspendSessionResponse, ApiError> {
        info!("suspend_session(\"{}\")", session_id);
        if !self.validate_token(context) {
            return Ok(SuspendSessionResponse::Unauthorized);
        }
        let Some(session) = self.find_session(session_id.clone()) else {
            if Self::stored_session(&session_id).is_some() {
                return Ok(SuspendSessionResponse::InvalidRequest(
                    SuspendError::InvalidState("The session is not running in this server".into())
                        .to_model(),
                ));
            }
            return Ok(SuspendSessionResponse::SessionNotFound);
        };
        let result = if req.dry_run == Some(true) {
            session.suspend_check(&req).await
        } else {
            session.suspend(&req).await
        };
        Ok(match result {
            Err(e) => SuspendSessionResponse::InvalidRequest(e.to_model()),
            Ok(check) if req.dry_run == Some(true) => SuspendSessionResponse::DryRunResult(check),
            Ok(check) if check.blockers.is_empty() => {
                SuspendSessionResponse::SuspendStarted(serde_json::json!({}))
            }
            Ok(check) => SuspendSessionResponse::TheSessionCannotBeSuspended(check),
        })
    }

    async fn cancel_suspend(
        &self,
        session_id: String,
        context: &C,
    ) -> Result<CancelSuspendResponse, ApiError> {
        info!("cancel_suspend(\"{}\")", session_id);
        if !self.validate_token(context) {
            return Ok(CancelSuspendResponse::Unauthorized);
        }
        let Some(session) = self.find_session(session_id) else {
            return Ok(CancelSuspendResponse::SessionNotFound);
        };
        Ok(match session.cancel_suspend().await {
            Ok(()) => CancelSuspendResponse::CancelRequested(serde_json::json!({})),
            Err(e) => CancelSuspendResponse::InvalidRequest(e.to_model()),
        })
    }

    async fn resume_session(
        &self,
        session_id: String,
        req: Option<models::ResumeSession>,
        context: &C,
    ) -> Result<ResumeSessionResponse, ApiError> {
        info!("resume_session(\"{}\")", session_id);
        if !self.validate_token(context) {
            return Ok(ResumeSessionResponse::Unauthorized);
        }
        let invalid = |e: SuspendError| Ok(ResumeSessionResponse::InvalidRequest(e.to_model()));
        let Some(store) = suspend::store() else {
            return invalid(SuspendError::Disabled);
        };
        let existing = self.find_session(session_id.clone());
        let record = match store.load(&session_id) {
            Ok(record) => record,
            Err(suspend::store::StoreError::NotFound(_)) if existing.is_none() => {
                return Ok(ResumeSessionResponse::SessionNotFound)
            }
            Err(e) => return invalid(e.into()),
        };
        if record.state != RecordState::Suspended {
            return invalid(SuspendError::InvalidState(format!(
                "The session is {:?}",
                record.state
            )));
        }
        if let Some(session) = &existing {
            let status = session.state.read().await.status;
            if status != models::Status::Suspended {
                return invalid(SuspendError::InvalidState(format!(
                    "The session is {}",
                    status
                )));
            }
        }
        if let Err(e) = store.acquire(&session_id) {
            return invalid(SuspendError::InvalidState(e.to_string()));
        }
        let req = req.unwrap_or_else(models::ResumeSession::new);
        let record = match store.update(&session_id, |r| {
            r.state = RecordState::Resuming;
            r.resume_attempts += 1;
            r.last_error = None;
            if let Some(metadata) = &req.client_metadata {
                r.client_metadata = Some(metadata.clone());
            }
        }) {
            Ok(record) => record,
            Err(e) => {
                store.release(&session_id);
                return invalid(e.into());
            }
        };

        // A fresh launch spec from the client wins over the stored one, but
        // the session goes back to the directory it was suspended in
        let mut model = req.launch.unwrap_or_else(|| record.launch.clone());
        model.session_id = session_id.clone();
        if std::path::Path::new(&record.launch.working_directory).is_dir() {
            model.working_directory = record.launch.working_directory.clone();
        }
        model.client_metadata = record.client_metadata.clone();
        model.workspace_key = record.workspace_id.clone();

        let session = match existing {
            Some(session) => session.relaunch(model).await,
            None => {
                let key = hex::encode(rand::Rng::gen::<[u8; 16]>(&mut rand::thread_rng()));
                KernelSession::new(
                    model,
                    key,
                    self.idle_nudge_tx.clone(),
                    self.reserved_ports.clone(),
                    Arc::downgrade(&self.mcp),
                )
                .await
            }
        };
        let session = match session {
            Ok(session) => session,
            Err(e) => {
                let _ = store.update(&session_id, |r| {
                    r.state = RecordState::Suspended;
                    r.last_error = Some(e.to_string());
                });
                store.release(&session_id);
                return invalid(SuspendError::Failed(e.to_string()));
            }
        };
        {
            let mut sessions = self.kernel_sessions.write().unwrap();
            sessions.retain(|s| s.connection.session_id != session_id);
            sessions.push(session.clone());
        }

        suspend::policy::on_start(&session.state).await;

        // In a task of its own, so that it finishes even if the client goes
        // away and this request is dropped
        let background = req.background.unwrap_or(false);
        let resume = tokio::spawn(async move { session.resume(record, background).await });
        Ok(match resume.await.expect("resume task failed") {
            Ok(result) => ResumeSessionResponse::Resumed(result),
            Err(ResumeError::Startup(e)) => ResumeSessionResponse::ResumeFailed(e),
            Err(ResumeError::Failed(e)) => ResumeSessionResponse::InvalidRequest(e.to_model()),
        })
    }

    async fn restore_session(
        &self,
        session_id: String,
        req: models::RestoreAction,
        context: &C,
    ) -> Result<RestoreSessionResponse, ApiError> {
        info!("restore_session(\"{}\", {})", session_id, req.action);
        if !self.validate_token(context) {
            return Ok(RestoreSessionResponse::Unauthorized);
        }
        let Some(session) = self.find_session(session_id) else {
            return Ok(RestoreSessionResponse::SessionNotFound);
        };
        Ok(match session.restore_control(&req).await {
            Ok(()) => RestoreSessionResponse::Done(serde_json::json!({})),
            Err(e) => RestoreSessionResponse::InvalidRequest(e.to_model()),
        })
    }

    async fn reassign_session(
        &self,
        session_id: String,
        req: models::ReassignSession,
        context: &C,
    ) -> Result<ReassignSessionResponse, ApiError> {
        info!("reassign_session({})", session_id);
        if !self.validate_token(context) {
            return Ok(ReassignSessionResponse::Unauthorized);
        }
        let Some(store) = suspend::store() else {
            return Ok(ReassignSessionResponse::InvalidRequest(
                SuspendError::Disabled.to_model(),
            ));
        };
        if let Some(session) = self.find_session(session_id.clone()) {
            if session.state.read().await.status != models::Status::Suspended {
                return Ok(ReassignSessionResponse::InvalidRequest(
                    SuspendError::InvalidState("The session is not suspended".into()).to_model(),
                ));
            }
        }
        if let Err(
            suspend::store::StoreError::NotFound(_) | suspend::store::StoreError::InvalidId(_),
        ) = store.load(&session_id)
        {
            return Ok(ReassignSessionResponse::SessionNotFound);
        }
        match Self::reassign_record(&session_id, &req) {
            Ok(record) => {
                // Listings and resume now go by the record
                self.kernel_sessions
                    .write()
                    .unwrap()
                    .retain(|s| s.connection.session_id != session_id);
                Ok(ReassignSessionResponse::Reassigned(
                    suspend::restore::active_session(&record),
                ))
            }
            Err(e) => Ok(ReassignSessionResponse::InvalidRequest(e.to_model())),
        }
    }

    async fn update_client_metadata(
        &self,
        session_id: String,
        req: models::UpdateClientMetadata,
        context: &C,
    ) -> Result<UpdateClientMetadataResponse, ApiError> {
        info!("update_client_metadata({})", session_id);
        if !self.validate_token(context) {
            return Ok(UpdateClientMetadataResponse::Unauthorized);
        }
        let session = self.find_session(session_id.clone());
        let stored = suspend::store().is_some_and(|store| store.load(&session_id).is_ok());
        if session.is_none() && !stored {
            return Ok(UpdateClientMetadataResponse::SessionNotFound);
        }

        // The stored record first, so a refusal changes nothing
        let record = if stored {
            match Self::update_record_metadata(&session_id, &req.client_metadata) {
                Ok(record) => Some(record),
                Err(e) => return Ok(UpdateClientMetadataResponse::InvalidRequest(e.to_model())),
            }
        } else {
            None
        };
        match (session, record) {
            (Some(session), _) => {
                session.state.write().await.client_metadata = Some(req.client_metadata);
                Ok(UpdateClientMetadataResponse::Updated(
                    session.as_active_session().await,
                ))
            }
            (None, Some(record)) => Ok(UpdateClientMetadataResponse::Updated(
                suspend::restore::active_session(&record),
            )),
            (None, None) => Ok(UpdateClientMetadataResponse::SessionNotFound),
        }
    }

    async fn get_suspended_variables(
        &self,
        session_id: String,
        context: &C,
    ) -> Result<GetSuspendedVariablesResponse, ApiError> {
        if !self.validate_token(context) {
            return Ok(GetSuspendedVariablesResponse::Unauthorized);
        }
        let Some(store) = suspend::store() else {
            return Ok(GetSuspendedVariablesResponse::InvalidRequest(
                SuspendError::Disabled.to_model(),
            ));
        };
        let Ok(record) = store.load(&session_id) else {
            return Ok(GetSuspendedVariablesResponse::SessionNotFound);
        };
        let path = store
            .kernel_path(&session_id, &record.kernel_dir)
            .map(|p| p.join("variables.json"));
        let variables = path
            .ok()
            .and_then(|p| std::fs::read(p).ok())
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_else(|| serde_json::json!({ "version": 1, "variables": [] }));
        Ok(GetSuspendedVariablesResponse::SavedVariables(variables))
    }

    async fn suspend_all(
        &self,
        req: models::SuspendAll,
        context: &C,
    ) -> Result<SuspendAllResponse, ApiError> {
        info!("suspend_all({:?})", req.mode);
        if !self.validate_token(context) {
            return Ok(SuspendAllResponse::Unauthorized);
        }
        if suspend::store().is_none() {
            return Ok(SuspendAllResponse::InvalidRequest(
                SuspendError::Disabled.to_model(),
            ));
        }
        Ok(
            match suspend::policy::suspend_all_request(self.kernel_sessions.clone(), &req).await {
                Ok((true, result)) => SuspendAllResponse::Results(result),
                Ok((false, result)) => SuspendAllResponse::Refused(result),
                Err(e) => SuspendAllResponse::InvalidRequest(e.to_model()),
            },
        )
    }

    async fn get_suspend_store(&self, context: &C) -> Result<GetSuspendStoreResponse, ApiError> {
        if !self.validate_token(context) {
            return Ok(GetSuspendStoreResponse::Unauthorized);
        }
        Ok(match suspend::store() {
            Some(store) => GetSuspendStoreResponse::TheSuspendStore(store.status()),
            None => GetSuspendStoreResponse::SuspendIsNotEnabled(SuspendError::Disabled.to_model()),
        })
    }

    async fn server_status(
        &self,
        _context: &C,
    ) -> Result<kallichore_api::ServerStatusResponse, ApiError> {
        // Make a copy of the active session list to avoid holding the lock
        let sessions = {
            let sessions = self.kernel_sessions.read().unwrap();
            sessions.clone()
        };

        // Aggregate busy/idle status across all sessions
        let mut busy = false;
        let mut active = 0;
        let mut earliest_busy: Option<std::time::Instant> = None;
        let mut latest_idle: Option<std::time::Instant> = None;
        for s in sessions.iter() {
            let state = s.state.read().await;
            if state.status == models::Status::Busy {
                // If the session is busy, set the busy flag and update the earliest
                // busy time (if multiple sessions are busy, we've been busy since
                // the earliest one)
                busy = true;
                earliest_busy = match earliest_busy {
                    Some(earliest) => match state.busy_since {
                        Some(busy_since) => {
                            if busy_since < earliest {
                                Some(busy_since)
                            } else {
                                earliest_busy
                            }
                        }
                        None => earliest_busy,
                    },
                    None => state.busy_since,
                };
            } else {
                // If the session is not busy, update the latest idle time (if
                // all sessions are idle, we've only been idle since the latest
                // one)
                latest_idle = match latest_idle {
                    Some(latest) => match state.idle_since {
                        Some(idle_since) => {
                            if idle_since > latest {
                                Some(idle_since)
                            } else {
                                latest_idle
                            }
                        }
                        None => latest_idle,
                    },
                    None => state.idle_since,
                };
            }
            if !matches!(
                state.status,
                models::Status::Exited | models::Status::Suspended
            ) {
                active += 1;
            }
        }

        // Compute the number of seconds since the last idle/busy event
        let now_instant = std::time::Instant::now();
        let idle_seconds = match sessions.len() {
            0 => {
                // If there are no sessions yet, we've been idle since the server started
                now_instant.duration_since(self.started_time).as_secs() as i32
            }
            _ => match latest_idle {
                Some(latest_idle) => now_instant.duration_since(latest_idle).as_secs() as i32,
                None => 0,
            },
        };

        let busy_seconds = match earliest_busy {
            Some(earliest_busy) => now_instant.duration_since(earliest_busy).as_secs() as i32,
            None => 0,
        };

        let started_datetime =
            match chrono::Duration::from_std(now_instant.duration_since(self.started_time)) {
                Ok(elapsed) => Utc::now() - elapsed,
                Err(_) => {
                    log::warn!(
                        "Unable to convert server start time to DateTime; using current time"
                    );
                    Utc::now()
                }
            };

        let uptime_seconds = now_instant.duration_since(self.started_time).as_secs();

        let resp = ServerStatus {
            busy,
            idle_seconds,
            busy_seconds,
            sessions: sessions.len() as i32,
            process_id: std::process::id() as i32,
            active,
            started: started_datetime,
            uptime_seconds: uptime_seconds as i32,
            version: env!("CARGO_PKG_VERSION").to_string(),
            server_id: Some(self.server_id.clone()),
            mcp: Some(self.mcp.status().await),
        };

        Ok(kallichore_api::ServerStatusResponse::ServerStatusAndInformation(resp))
    }

    /// Register (or re-register) a Positron workspace, starting the MCP
    /// listener if this is the first one.
    async fn register_mcp_workspace(
        &self,
        registration: models::McpWorkspaceRegistration,
        context: &C,
    ) -> Result<RegisterMcpWorkspaceResponse, ApiError> {
        let ctx_span: &dyn Has<XSpanIdString> = context;
        info!(
            "register_mcp_workspace(\"{}\") - X-Span-ID: {:?}",
            registration.display_name,
            ctx_span.get().0.clone(),
        );

        if !self.validate_token(context) {
            return Ok(RegisterMcpWorkspaceResponse::Unauthorized);
        }

        let preferred_port = registration
            .preferred_port
            .and_then(|port| u16::try_from(port).ok());
        let port = match self.mcp.ensure_listener(preferred_port).await {
            Ok(port) => port,
            Err(e) => {
                return Ok(RegisterMcpWorkspaceResponse::InvalidRequest(
                    models::Error {
                        code: "mcp_listener_failed".to_string(),
                        message: format!("Failed to start the MCP listener: {}", e),
                        details: None,
                    },
                ));
            }
        };

        let (workspace_id, token) = self.mcp.registry.register(&registration).await;
        info!(
            "MCP workspace '{}' ({}) registered on port {}",
            workspace_id, registration.display_name, port
        );

        Ok(RegisterMcpWorkspaceResponse::WorkspaceRegistered(
            models::McpWorkspace {
                // Each workspace has an endpoint of its own, so an agent
                // holding one workspace's URL cannot end up talking to
                // another's.
                url: crate::mcp::listener::endpoint_url(port, &workspace_id),
                workspace_id,
                token,
                port: port as i32,
            },
        ))
    }

    /// Deregister a Positron workspace, stopping the MCP listener when the
    /// last one goes away.
    async fn deregister_mcp_workspace(
        &self,
        workspace_id: String,
        context: &C,
    ) -> Result<DeregisterMcpWorkspaceResponse, ApiError> {
        let ctx_span: &dyn Has<XSpanIdString> = context;
        info!(
            "deregister_mcp_workspace(\"{}\") - X-Span-ID: {:?}",
            workspace_id,
            ctx_span.get().0.clone(),
        );

        if !self.validate_token(context) {
            return Ok(DeregisterMcpWorkspaceResponse::Unauthorized);
        }

        if !self.mcp.registry.deregister(&workspace_id).await {
            return Ok(DeregisterMcpWorkspaceResponse::WorkspaceNotFound);
        }
        self.mcp.drop_service(&workspace_id).await;
        info!("MCP workspace '{}' deregistered", workspace_id);

        if self.mcp.registry.is_empty().await {
            self.mcp.stop_listener().await;
        }

        Ok(DeregisterMcpWorkspaceResponse::WorkspaceDeregistered)
    }

    /// The frontend channel is upgraded to a WebSocket before it reaches the
    /// generated routing, so this is only hit by requests that never asked to
    /// upgrade.
    async fn mcp_workspace_channel(
        &self,
        workspace_id: String,
        context: &C,
    ) -> Result<McpWorkspaceChannelResponse, ApiError> {
        if !self.validate_token(context) {
            return Ok(McpWorkspaceChannelResponse::Unauthorized);
        }
        if !self.mcp.registry.contains(&workspace_id).await {
            return Ok(McpWorkspaceChannelResponse::WorkspaceNotFound);
        }
        Ok(McpWorkspaceChannelResponse::InvalidRequest(models::Error {
            code: "upgrade_required".to_string(),
            message: "The MCP frontend channel requires a WebSocket upgrade".to_string(),
            details: None,
        }))
    }

    async fn client_heartbeat(
        &self,
        client_heartbeat: models::ClientHeartbeat,
        context: &C,
    ) -> Result<ClientHeartbeatResponse, ApiError> {
        let ctx_span: &dyn Has<XSpanIdString> = context;
        trace!(
            "client_heartbeat - X-Span-ID: {:?}",
            ctx_span.get().0.clone()
        );
        let process_id = match client_heartbeat.process_id {
            Some(pid) => Some(pid as u32),
            None => None,
        };
        match self.idle_nudge_tx.send(process_id).await {
            Ok(_) => {
                log::trace!("Client heartbeat processed successfully");
            }
            Err(e) => {
                // This is a fire-and-forget operation, so we don't need to
                // return an error to the client.
                log::error!("Failed to send client heartbeat: {}", e);
            }
        }
        Ok(ClientHeartbeatResponse::HeartbeatReceived(
            serde_json::Value::Null,
        ))
    }

    async fn shutdown_server(
        &self,
        req: Option<models::ShutdownServer>,
        context: &C,
    ) -> Result<ShutdownServerResponse, ApiError> {
        let ctx_span: &dyn Has<XSpanIdString> = context;
        info!(
            "shutdown_server - X-Span-ID: {:?}",
            ctx_span.get().0.clone()
        );

        // Token validation
        if !self.validate_token(context) {
            return Ok(ShutdownServerResponse::Unauthorized);
        }

        let suspend = match req.and_then(|r| r.suspend) {
            Some(true) if suspend::store().is_none() => {
                return Ok(ShutdownServerResponse::ShutdownFailed(
                    SuspendError::Disabled.to_model(),
                ))
            }
            Some(true) => Some(SuspendReason::Shutdown),
            Some(false) => None,
            None => suspend::policy::shutdown_suspend(SuspendReason::Shutdown),
        };
        tokio::spawn(suspend::policy::shutdown_and_exit(
            self.kernel_sessions.clone(),
            suspend,
            true,
        ));
        Ok(ShutdownServerResponse::ShuttingDown(
            serde_json::Value::Null,
        ))
    }

    async fn get_server_configuration(
        &self,
        context: &C,
    ) -> Result<kallichore_api::GetServerConfigurationResponse, ApiError> {
        let ctx_span: &dyn Has<XSpanIdString> = context;
        info!(
            "get_server_configuration - X-Span-ID: {:?}",
            ctx_span.get().0.clone()
        );

        // Read the idle_shutdown_hours from the shared value
        let idle_hours = {
            // Get a lock on the value and read it
            let idle_hours_guard = self.idle_shutdown_hours.read().unwrap();

            // Convert Option<u16> to Option<i32>
            idle_hours_guard.map(|hours| hours as i32)
        };

        // Read the resource_sample_interval_ms from the shared value
        let resource_interval = {
            let resource_interval_guard = self.resource_sample_interval_ms.read().unwrap();
            Some(*resource_interval_guard as i32)
        };

        // Read the resource_include_children flag from the shared value
        let include_children = {
            let include_children_guard = self.resource_include_children.read().unwrap();
            Some(*include_children_guard)
        };

        // Convert log_level from String to ServerConfigurationLogLevel
        let log_level_enum =
            self.log_level
                .as_ref()
                .and_then(|level_str| match level_str.as_str() {
                    "trace" => Some(ServerConfigurationLogLevel::Trace),
                    "debug" => Some(ServerConfigurationLogLevel::Debug),
                    "info" => Some(ServerConfigurationLogLevel::Info),
                    "warn" => Some(ServerConfigurationLogLevel::Warn),
                    "error" => Some(ServerConfigurationLogLevel::Error),
                    _ => None,
                });

        // Return the server configuration
        Ok(
            kallichore_api::GetServerConfigurationResponse::TheCurrentServerConfiguration({
                let settings = suspend::policy::settings();
                let store = suspend::store();
                let enabled = store.is_some();
                models::ServerConfiguration {
                    idle_shutdown_hours: idle_hours,
                    resource_sample_interval_ms: resource_interval,
                    resource_include_children: include_children,
                    log_level: log_level_enum,
                    shutdown_action: Some(settings.shutdown_action),
                    suspend_max_bytes: store.as_ref().map(|s| s.max_bytes() as i64),
                    suspend_dir: store.map(|s| s.root().display().to_string()),
                    suspend_expire_days: enabled.then_some(settings.expire_days as i32),
                    suspend_unserializable: enabled.then_some(settings.unserializable),
                    no_client_grace_seconds: Some(settings.no_client_grace.as_secs() as i32),
                    idle_suspend_seconds: Some(settings.idle_suspend.as_secs() as i32),
                    idle_suspend_blocked: Some(settings.idle_suspend_blocked),
                }
            }),
        )
    }

    async fn set_server_configuration(
        &self,
        configuration: models::ServerConfiguration,
        context: &C,
    ) -> Result<SetServerConfigurationResponse, ApiError> {
        let ctx_span: &dyn Has<XSpanIdString> = context;
        info!(
            "set_server_configuration - X-Span-ID: {:?}",
            ctx_span.get().0.clone()
        );

        if !self.validate_token(context) {
            return Ok(SetServerConfigurationResponse::Unauthorized);
        }

        if let Err(e) = Self::set_suspend_configuration(&configuration) {
            return Ok(SetServerConfigurationResponse::Error(e));
        }
        if configuration.suspend_dir.is_some() {
            self.forget_unstored_suspended().await;
        }

        // Check if idle_shutdown_hours is provided in the configuration
        if let Some(idle_hours) = configuration.idle_shutdown_hours {
            let new_idle_hours = if idle_hours < 0 {
                // Special case: negative value means the server should run
                // indefinitely
                None
            } else {
                // Convert to u16, handling potential overflow
                match u16::try_from(idle_hours) {
                    Ok(hours) => Some(hours),
                    Err(_) => {
                        return Ok(SetServerConfigurationResponse::Error(models::Error {
                            code: "400".to_string(),
                            message: "idle_shutdown_hours is too large".to_string(),
                            details: None,
                        }));
                    }
                }
            };

            // Update the stored value by sending a message to the idle_poll_task
            if let Err(e) = self.idle_config_update_tx.send(new_idle_hours).await {
                log::error!("Failed to send idle configuration update: {:?}", e);
                return Ok(SetServerConfigurationResponse::Error(models::Error {
                    code: "500".to_string(),
                    message: "Failed to update idle shutdown configuration".to_string(),
                    details: Some(e.to_string()),
                }));
            }

            // Update the stored value in the Server struct using the thread-safe RwLock
            {
                let mut idle_hours_guard = self.idle_shutdown_hours.write().unwrap();
                *idle_hours_guard = new_idle_hours;
            }
        }

        // Check if resource_sample_interval_ms is provided in the configuration
        if let Some(interval_ms) = configuration.resource_sample_interval_ms {
            // Validate the value (must be non-negative)
            if interval_ms < 0 {
                return Ok(SetServerConfigurationResponse::Error(models::Error {
                    code: "400".to_string(),
                    message: "resource_sample_interval_ms must be non-negative".to_string(),
                    details: None,
                }));
            }

            // Enforce a minimum interval of 100 ms so we don't try to sample
            // too frequently
            let new_interval_ms = if interval_ms > 0 && interval_ms < 100 {
                log::warn!("Requested resource_sample_interval_ms is too low: {}. Setting to minimum of 100 ms.", interval_ms);
                100
            } else {
                interval_ms as u64
            };

            // Update the stored value by sending a message to the resource monitor
            if let Err(e) = self.resource_interval_update_tx.send(new_interval_ms).await {
                log::error!("Failed to send resource interval update: {:?}", e);
                return Ok(SetServerConfigurationResponse::Error(models::Error {
                    code: "500".to_string(),
                    message: "Failed to update resource sample interval configuration".to_string(),
                    details: Some(e.to_string()),
                }));
            }

            // Note: The shared storage is updated by the resource monitor task itself
            // when it receives the update message, so we don't need to update it here
        }

        // Check if resource_include_children is provided in the configuration
        if let Some(include_children) = configuration.resource_include_children {
            // The resource monitor reads this on each tick, so updating the
            // shared value is all that's needed to take effect.
            let mut include_children_guard = self.resource_include_children.write().unwrap();
            if *include_children_guard != include_children {
                log::info!(
                    "Updating resource monitor to {} child processes in session usage",
                    if include_children {
                        "include"
                    } else {
                        "exclude"
                    }
                );
                *include_children_guard = include_children;
            }
        }

        // Return success
        Ok(SetServerConfigurationResponse::ConfigurationUpdated(
            serde_json::Value::Null,
        ))
    }
}

impl<C> Server<C> {
    /// Handle websocket upgrade request for channels
    /// This is the actual implementation that handles the raw HTTP request
    async fn handle_channels_websocket_request(
        &self,
        request: hyper::Request<Incoming>,
        session_id: String,
        _context: &C,
    ) -> Result<Response<BoxBody<bytes::Bytes, std::io::Error>>, ApiError> {
        // TODO: This should also validate the bearer token to initiate the
        // websocket connection
        log::debug!(
            "Upgrading channel connection to websocket for session '{}'",
            session_id
        );
        let derived = {
            let headers = request.headers();
            let key = headers.get(SEC_WEBSOCKET_KEY);
            key.map(|k| derive_accept_key(k.as_bytes()))
        };
        let version = request.version();
        let kernel_sessions = self.kernel_sessions.clone();
        {
            // Validate the session ID before upgrading the connection
            let kernel_sessions = kernel_sessions.read().unwrap();
            if kernel_sessions
                .iter()
                .find(|s| s.connection.session_id == session_id)
                .is_none()
            {
                let err = KSError::SessionNotFound(session_id.clone());
                err.log();
                let err = err.to_json(Some(
                    "Establishing a websocket connection requires a valid session ID".to_string(),
                ));
                // Serialize the error to JSON
                let err = serde_json::to_string(&err).unwrap();
                let body = Full::new(bytes::Bytes::from(err))
                    .map_err(|_| std::io::Error::new(std::io::ErrorKind::Other, "infallible"))
                    .boxed();
                let mut response = Response::new(body);
                *response.status_mut() = StatusCode::BAD_REQUEST;
                return Ok(response);
            }
        };

        let client_sessions: Arc<RwLock<Vec<ClientSession>>> = self.client_sessions.clone();
        {
            // Check if the session already exists
            let mut client_sessions = client_sessions.write().unwrap();
            let index = client_sessions
                .iter()
                .position(|s| s.connection.session_id == session_id);
            match index {
                Some(pos) => {
                    let session = client_sessions.get(pos).unwrap();
                    // Disconnect the existing session
                    log::debug!("Disconnecting existing client session for '{}'", session_id);
                    session.disconnect.notify(usize::MAX);
                    // Remove the existing session
                    client_sessions.remove(pos);
                }
                None => {
                    log::trace!("No existing client session found for '{}'", session_id);
                }
            }
        }

        // In hyper 1.x, we must initiate the upgrade BEFORE spawning the task
        // The upgrade future captures the request and will complete when the response is sent
        let upgrade_future = hyper::upgrade::on(request);

        tokio::task::spawn(async move {
            match upgrade_future.await {
                Ok(upgraded) => {
                    log::debug!("Creating session for websocket connection");

                    // Find the kernel session with the given ID
                    let client_session = {
                        let sessions = kernel_sessions.read().unwrap();
                        let session = sessions
                            .iter()
                            .find(|s| s.connection.session_id == session_id)
                            .expect("Session not found");

                        let ws_zmq_tx = session.ws_zmq_tx.clone();
                        let ws_json_rx = session.ws_json_rx.clone();
                        let connection = session.connection.clone();
                        let state = session.state.clone();
                        ClientSession::new(connection, ws_json_rx, ws_zmq_tx, state, None)
                    };

                    // Add it to the list of client sessions
                    {
                        let mut client_sessions = client_sessions.write().unwrap();
                        client_sessions.push(client_session.clone());
                    }

                    log::debug!(
                        "Connection upgraded to websocket for session '{}'",
                        session_id
                    );

                    // Wrap in TokioIo to convert from futures::io to tokio::io
                    let io = TokioIo::new(upgraded);
                    let stream = WebSocketStream::from_raw_socket(io, Role::Server, None).await;
                    client_session.handle_channel_ws(stream).await;
                }
                Err(e) => {
                    log::error!("Failed to upgrade channel connection to websocket: {}", e);
                }
            }
        });
        let upgrade = HeaderValue::from_static("Upgrade");
        let websocket = HeaderValue::from_static("websocket");
        let body = Empty::<bytes::Bytes>::new()
            .map_err(|_| std::io::Error::new(std::io::ErrorKind::Other, "infallible"))
            .boxed();
        let mut response = Response::new(body);
        *response.status_mut() = StatusCode::SWITCHING_PROTOCOLS;
        *response.version_mut() = version;
        response.headers_mut().append(CONNECTION, upgrade);
        response.headers_mut().append(UPGRADE, websocket);
        response
            .headers_mut()
            .append(SEC_WEBSOCKET_ACCEPT, derived.unwrap().parse().unwrap());
        Ok(response)
    }

    /// Handle the WebSocket upgrade for an MCP frontend channel.
    ///
    /// Unlike session channels, this upgrades in place on every transport: the
    /// frontend is a single long-lived connection per window, so there is no
    /// reason to hand out a separate endpoint.
    async fn handle_mcp_workspace_channel_request(
        &self,
        request: hyper::Request<Incoming>,
        workspace_id: String,
        context: &C,
    ) -> Result<Response<BoxBody<bytes::Bytes, std::io::Error>>, ApiError>
    where
        C: Has<Option<AuthData>>,
    {
        if !self.validate_token(context) {
            return Ok(text_response(
                StatusCode::UNAUTHORIZED,
                "Unauthorized".to_string(),
            ));
        }

        if !self.mcp.registry.contains(&workspace_id).await {
            return Ok(text_response(
                StatusCode::NOT_FOUND,
                format!("No MCP workspace registered with ID '{}'", workspace_id),
            ));
        }

        let derived = request
            .headers()
            .get(SEC_WEBSOCKET_KEY)
            .map(|key| derive_accept_key(key.as_bytes()));
        let Some(derived) = derived else {
            return Ok(text_response(
                StatusCode::BAD_REQUEST,
                "The MCP frontend channel requires a WebSocket upgrade".to_string(),
            ));
        };
        let version = request.version();

        let upgrade_future = hyper::upgrade::on(request);
        let mcp = self.mcp.clone();
        tokio::task::spawn(async move {
            match upgrade_future.await {
                Ok(upgraded) => {
                    let io = TokioIo::new(upgraded);
                    let stream = WebSocketStream::from_raw_socket(io, Role::Server, None).await;
                    crate::mcp::channel::run(mcp, workspace_id, stream).await;
                }
                Err(e) => {
                    log::error!("Failed to upgrade MCP frontend channel: {}", e);
                }
            }
        });

        let body = Empty::<bytes::Bytes>::new()
            .map_err(|_| std::io::Error::new(std::io::ErrorKind::Other, "infallible"))
            .boxed();
        let mut response = Response::new(body);
        *response.status_mut() = StatusCode::SWITCHING_PROTOCOLS;
        *response.version_mut() = version;
        response
            .headers_mut()
            .append(CONNECTION, HeaderValue::from_static("Upgrade"));
        response
            .headers_mut()
            .append(UPGRADE, HeaderValue::from_static("websocket"));
        response
            .headers_mut()
            .append(SEC_WEBSOCKET_ACCEPT, derived.parse().unwrap());
        Ok(response)
    }

    /// Create a Unix domain socket for the session and return its path
    #[cfg(unix)]
    async fn create_domain_socket_channel(
        &self,
        session_id: String,
    ) -> Result<ChannelsUpgradeResponse, ApiError> {
        use std::os::unix::fs::PermissionsExt;
        use tokio::net::UnixListener;

        log::info!(
            "create_domain_socket_channel: starting for session {}",
            session_id
        );

        // Name the socket after a hash of the full session ID and server PID, so
        // that it is unique per session, short, and safe as a file name
        let hash = {
            use std::collections::hash_map::DefaultHasher;
            use std::hash::{Hash, Hasher};

            let mut hasher = DefaultHasher::new();
            session_id.hash(&mut hasher);
            std::process::id().hash(&mut hasher);
            hasher.finish()
        };
        let socket_path = self
            .get_socket_directory()
            .join(format!("kcs-{:x}.sock", hash));

        let path_str = socket_path.to_string_lossy();
        if path_str.len() > crate::transport::UNIX_SOCKET_PATH_MAX {
            let error_msg = format!(
                "Cannot create session socket: path is too long ({} chars): {}",
                path_str.len(),
                path_str
            );
            log::error!("create_domain_socket_channel: {}", error_msg);
            return Ok(ChannelsUpgradeResponse::InvalidRequest(models::Error {
                message: error_msg,
                code: "socket_path_too_long".to_string(),
                details: None,
            }));
        }

        info!(
            "Creating Unix domain socket for session '{}' at {:?}",
            session_id, socket_path
        );

        // Remove existing socket file if it exists
        if socket_path.exists() {
            if let Err(e) = std::fs::remove_file(&socket_path) {
                log::warn!(
                    "Failed to remove existing socket file '{:?}': {}",
                    socket_path,
                    e
                );
            }
        }

        // Create the Unix domain socket
        match UnixListener::bind(&socket_path) {
            Ok(listener) => {
                log::info!(
                    "create_domain_socket_channel: successfully created listener for session {}",
                    session_id
                );

                // Register the socket path for cleanup
                {
                    let mut active_sockets = self.active_domain_sockets.write().unwrap();
                    active_sockets.push(socket_path.clone());
                }

                // Set appropriate permissions on the socket file (readable/writable by owner)
                if let Err(e) =
                    std::fs::set_permissions(&socket_path, std::fs::Permissions::from_mode(0o600))
                {
                    log::warn!(
                        "Failed to set permissions on socket file '{:?}': {}",
                        socket_path,
                        e
                    );
                }

                info!(
                    "Created Unix domain socket for session '{}' at {:?}",
                    session_id, socket_path
                );

                // Spawn a task to handle connections to this domain socket
                let kernel_sessions = self.kernel_sessions.clone();
                let client_sessions = self.client_sessions.clone();
                let socket_path_for_task = socket_path.clone();
                let session_id_for_task = session_id.clone();
                let active_sockets_for_cleanup = self.active_domain_sockets.clone();

                tokio::spawn(async move {
                    Self::handle_domain_socket_connections(
                        listener,
                        session_id_for_task,
                        kernel_sessions,
                        client_sessions,
                        socket_path_for_task,
                        active_sockets_for_cleanup,
                    )
                    .await;
                });

                let path_string = socket_path.to_string_lossy().to_string();
                log::info!(
                    "create_domain_socket_channel: returning path {} for session {}",
                    path_string,
                    session_id
                );

                // Return the socket path
                Ok(ChannelsUpgradeResponse::UpgradedConnection(path_string))
            }
            Err(e) => {
                let error_msg = format!("Failed to create Unix domain socket: {}", e);
                log::error!("create_domain_socket_channel: {}", error_msg);
                Ok(ChannelsUpgradeResponse::InvalidRequest(models::Error {
                    message: error_msg,
                    code: "domain_socket_error".to_string(),
                    details: None,
                }))
            }
        }
    }

    /// Handle incoming connections to a Unix domain socket
    #[cfg(unix)]
    async fn handle_domain_socket_connections(
        listener: tokio::net::UnixListener,
        session_id: String,
        kernel_sessions: Arc<RwLock<Vec<KernelSession>>>,
        client_sessions: Arc<RwLock<Vec<ClientSession>>>,
        socket_path: PathBuf,
        active_sockets: Arc<RwLock<Vec<PathBuf>>>,
    ) {
        info!(
            "Starting to handle connections for Unix domain socket at {:?}",
            socket_path
        );

        while let Ok((stream, _)) = listener.accept().await {
            info!(
                "Accepted connection on Unix domain socket for session '{}'",
                session_id
            );

            // Check if the session already exists and disconnect the existing one
            {
                let mut client_sessions_guard = client_sessions.write().unwrap();
                let index = client_sessions_guard
                    .iter()
                    .position(|s| s.connection.session_id == session_id);
                match index {
                    Some(pos) => {
                        let session = client_sessions_guard.get(pos).unwrap();
                        log::debug!("Disconnecting existing client session for '{}'", session_id);
                        session.disconnect.notify(usize::MAX);
                        client_sessions_guard.remove(pos);
                    }
                    None => {
                        log::trace!("No existing client session found for '{}'", session_id);
                    }
                }
            }

            // Create a new client session for this domain socket connection
            let client_session = {
                let sessions = kernel_sessions.read().unwrap();
                let kernel_session = sessions
                    .iter()
                    .find(|s| s.connection.session_id == session_id);

                match kernel_session {
                    Some(session) => {
                        let ws_zmq_tx = session.ws_zmq_tx.clone();
                        let ws_json_rx = session.ws_json_rx.clone();
                        let connection = session.connection.clone();
                        let state = session.state.clone();
                        let socket_path_str = socket_path.to_string_lossy().to_string();
                        ClientSession::new(
                            connection,
                            ws_json_rx,
                            ws_zmq_tx,
                            state,
                            Some(socket_path_str),
                        )
                    }
                    None => {
                        log::error!(
                            "Session '{}' not found when creating domain socket client",
                            session_id
                        );
                        continue;
                    }
                }
            };

            // Add it to the list of client sessions
            {
                let mut client_sessions_guard = client_sessions.write().unwrap();
                client_sessions_guard.push(client_session.clone());
            }

            // Handle the domain socket connection
            let session_id_for_handler = session_id.clone();
            tokio::spawn(async move {
                client_session
                    .handle_domain_socket_connection(stream, session_id_for_handler)
                    .await;
            });
        }

        // Clean up the socket file when we're done and unregister it
        Self::cleanup_domain_socket(&socket_path, &active_sockets);
    }

    /// Clean up a Unix domain socket file and unregister it from active sockets
    #[cfg(unix)]
    fn cleanup_domain_socket(socket_path: &PathBuf, active_sockets: &Arc<RwLock<Vec<PathBuf>>>) {
        // Remove from active sockets list
        {
            let mut sockets = active_sockets.write().unwrap();
            if let Some(pos) = sockets.iter().position(|path| path == socket_path) {
                sockets.remove(pos);
                log::debug!("Unregistered domain socket: {:?}", socket_path);
            }
        }

        // Remove the socket file
        if socket_path.exists() {
            if let Err(e) = std::fs::remove_file(&socket_path) {
                log::warn!("Failed to remove socket file '{:?}': {}", socket_path, e);
            } else {
                log::info!("Cleaned up domain socket file: {:?}", socket_path);
            }
        }
    }

    /// Create a Windows named pipe for the session and return its path
    #[cfg(windows)]
    async fn create_named_pipe_channel(
        &self,
        session_id: String,
    ) -> Result<ChannelsUpgradeResponse, ApiError> {
        use uuid::Uuid;

        log::info!(
            "create_named_pipe_channel: starting for session {}",
            session_id
        );

        // Generate a unique pipe name
        let pipe_name = format!(r"\\.\pipe\kallichore-{}", Uuid::new_v4().simple());

        info!(
            "Creating named pipe for session '{}' at {}",
            session_id, pipe_name
        );

        // Create the pipe before returning its name, so that the client can
        // open it right away
        let pipe_server =
            match tokio::net::windows::named_pipe::ServerOptions::new().create(&pipe_name) {
                Ok(server) => server,
                Err(e) => {
                    let message = format!("Failed to create named pipe {}: {}", pipe_name, e);
                    log::error!("create_named_pipe_channel: {}", message);
                    return Ok(ChannelsUpgradeResponse::InvalidRequest(models::Error {
                        message,
                        code: "named_pipe_error".to_string(),
                        details: None,
                    }));
                }
            };

        // Spawn a task to handle connections to this named pipe
        let kernel_sessions = self.kernel_sessions.clone();
        let client_sessions = self.client_sessions.clone();
        let pipe_name_for_task = pipe_name.clone();
        let session_id_for_task = session_id.clone();

        tokio::spawn(async move {
            Self::handle_named_pipe_connections(
                pipe_server,
                pipe_name_for_task,
                session_id_for_task,
                kernel_sessions,
                client_sessions,
            )
            .await;
        });

        log::info!(
            "create_named_pipe_channel: returning path {} for session {}",
            pipe_name,
            session_id
        );

        // Return the pipe name
        Ok(ChannelsUpgradeResponse::UpgradedConnection(pipe_name))
    }
    /// Handle incoming connections to a Windows named pipe
    #[cfg(windows)]
    async fn handle_named_pipe_connections(
        pipe_server: tokio::net::windows::named_pipe::NamedPipeServer,
        pipe_name: String,
        session_id: String,
        kernel_sessions: Arc<RwLock<Vec<KernelSession>>>,
        client_sessions: Arc<RwLock<Vec<ClientSession>>>,
    ) {
        log::info!(
            "Named pipe handler started for {} and session {}",
            pipe_name,
            session_id
        );

        // Wait for a client to connect
        match pipe_server.connect().await {
            Ok(()) => {
                log::info!("Client connected to named pipe: {}", pipe_name);
            }
            Err(e) => {
                log::error!(
                    "Failed to connect client on named pipe {}: {}",
                    pipe_name,
                    e
                );
                return;
            }
        }

        // Find the kernel session for this session_id
        let client_session = {
            let sessions = kernel_sessions.read().unwrap();
            let session = sessions
                .iter()
                .find(|s| s.connection.session_id == session_id)
                .cloned();

            match session {
                Some(session) => {
                    let ws_zmq_tx = session.ws_zmq_tx.clone();
                    let ws_json_rx = session.ws_json_rx.clone();
                    let connection = session.connection.clone();
                    let state = session.state.clone();
                    Some(ClientSession::new(
                        connection, ws_json_rx, ws_zmq_tx, state, None,
                    ))
                }
                None => {
                    log::error!("Kernel session {} not found for named pipe", session_id);
                    None
                }
            }
        };

        let client_session = match client_session {
            Some(session) => session,
            None => return,
        };

        // Add to client sessions list
        {
            let mut sessions = client_sessions.write().unwrap();
            sessions.push(client_session.clone());
        }

        // Handle the named pipe connection
        let session_id_clone = session_id.clone();
        client_session
            .handle_named_pipe_stream(pipe_server, session_id_clone)
            .await;
    }
}

// Implement ApiWebsocketExt trait to provide access to channels_websocket_request
impl<C> ApiWebsocketExt<C> for Server<C>
where
    C: Has<XSpanIdString>
        + Has<Option<Authorization>>
        + Has<Option<AuthData>>
        + Send
        + Sync
        + Clone
        + 'static,
{
    fn mcp_workspace_channel_request(
        &self,
        request: hyper::Request<Incoming>,
        workspace_id: String,
        context: &C,
    ) -> BoxFuture<'static, Result<Response<BoxBody<bytes::Bytes, std::io::Error>>, ApiError>> {
        let server = self.clone();
        let context = context.clone();
        Box::pin(async move {
            server
                .handle_mcp_workspace_channel_request(request, workspace_id, &context)
                .await
        })
    }

    fn channels_websocket_request(
        &self,
        request: hyper::Request<Incoming>,
        session_id: String,
        context: &C,
    ) -> BoxFuture<'static, Result<Response<BoxBody<bytes::Bytes, std::io::Error>>, ApiError>> {
        // Clone the data we need since we're moving into the future
        let server = self.clone();
        let context = context.clone();

        Box::pin(async move {
            // Call the actual implementation method and convert ApiError to swagger::ApiError
            match server
                .handle_channels_websocket_request(request, session_id, &context)
                .await
            {
                Ok(response) => Ok(response),
                Err(api_error) => Err(ApiError(format!("Websocket error: {}", api_error))),
            }
        })
    }
}

/// Remove the main server socket (if the server created it) and the
/// per-session domain sockets.
#[cfg(unix)]
fn remove_domain_sockets(
    main_server_socket: Option<String>,
    active_domain_sockets: &RwLock<Vec<PathBuf>>,
) {
    #[cfg(unix)]
    {
        // Clean up the main server socket if it was created by the server
        if let Some(ref main_socket_path) = main_server_socket {
            let socket_path = PathBuf::from(main_socket_path);
            log::debug!("Cleaning up main server socket: {:?}", socket_path);
            if socket_path.exists() {
                if let Err(e) = std::fs::remove_file(&socket_path) {
                    log::warn!(
                        "Failed to remove main server socket file '{:?}' during shutdown: {}",
                        socket_path,
                        e
                    );
                }
            }
        }

        // Clean up per-session domain sockets
        let active_sockets = active_domain_sockets.read().unwrap().clone();
        for socket_path in active_sockets {
            log::info!("Cleaning up domain socket on shutdown: {:?}", socket_path);
            if socket_path.exists() {
                if let Err(e) = std::fs::remove_file(&socket_path) {
                    log::warn!(
                        "Failed to remove socket file '{:?}' during shutdown: {}",
                        socket_path,
                        e
                    );
                } else {
                    log::info!("Successfully removed domain socket: {:?}", socket_path);
                }
            }
        }
        // Clear the list
        {
            let mut sockets = active_domain_sockets.write().unwrap();
            sockets.clear();
        }
    }
}

/// Shut down on a signal. A client attaching does not cancel this shutdown.
#[cfg(unix)]
fn handle_shutdown_signal<C>(server: &Server<C>) {
    tokio::spawn(suspend::policy::shutdown_and_exit(
        server.kernel_sessions.clone(),
        suspend::policy::shutdown_suspend(SuspendReason::Shutdown),
        false,
    ));
}

impl<C> Server<C> {
    /// Clean up domain sockets associated with a specific session
    fn cleanup_session_domain_sockets(&self, _session_id: &str) {
        #[cfg(unix)]
        {
            let session_id = _session_id;
            // Find and clean up any domain sockets associated with this session
            // Note: We don't have a direct session_id -> socket_path mapping,
            // but we clean up sockets when client sessions disconnect
            let client_sessions = self.client_sessions.read().unwrap();
            for client_session in client_sessions.iter() {
                if client_session.connection.session_id == session_id {
                    if let Some(socket_path_str) = &client_session.socket_path {
                        let socket_path = PathBuf::from(socket_path_str);
                        Self::cleanup_domain_socket(&socket_path, &self.active_domain_sockets);
                    }
                }
            }
        }
    }

    /// A function that removes this server's domain sockets.
    fn socket_cleanup(&self) -> Box<dyn FnOnce() + Send> {
        #[cfg(unix)]
        {
            let main_server_socket = self.main_server_socket.clone();
            let active_domain_sockets = self.active_domain_sockets.clone();
            Box::new(move || remove_domain_sockets(main_server_socket, &active_domain_sockets))
        }
        #[cfg(not(unix))]
        Box::new(|| {})
    }

    /// Get the socket directory to use for Unix domain sockets
    #[cfg(unix)]
    fn get_socket_directory(&self) -> PathBuf {
        use std::env;

        if let Some(ref dir) = self.socket_dir {
            // Use the explicitly provided socket directory
            PathBuf::from(dir)
        } else {
            // Try XDG runtime directory first, then fall back to temp directory
            if let Ok(xdg_runtime_dir) = env::var("XDG_RUNTIME_DIR") {
                PathBuf::from(xdg_runtime_dir)
            } else {
                env::temp_dir()
            }
        }
    }
}
