//
// stdio_bridge.rs
//
// Copyright (C) 2026 Posit Software, PBC. All rights reserved.
// Licensed under the Elastic License 2.0. See LICENSE.txt for license information.
//
//

//! A stdio MCP server that relays to a workspace's HTTP endpoint.
//!
//! Almost every MCP client can start a server as a child process and talk to
//! it over stdin and stdout, and a client configured that way needs nothing
//! but a command line: no URL, no token, nothing that goes stale when the
//! supervisor restarts. `kcserver mcp-stdio` is that command; Positron
//! configures agents with a `positron-mcp` script in the connections directory
//! that runs it, so the command line does not move when Positron is updated.
//! It holds no sessions of its own; it finds the endpoint of the workspace the
//! client is working in and relays each JSON-RPC message to it over HTTP, so
//! the server the client ends up talking to is the same one every other agent
//! reaches.
//!
//! The endpoint is found in this order:
//!
//! 1. The workspace named with `--workspace`, looked up in the connections
//!    directory.
//! 2. `POSITRON_MCP_URL` and `POSITRON_MCP_TOKEN`, which Positron publishes to
//!    its terminals and `kcserver` to the kernels it starts. When that
//!    endpoint stops answering, its workspace is looked up in the connections
//!    directory instead, which is where a supervisor restart leaves its new
//!    address.
//! 3. The workspace in the connections directory whose folder contains the
//!    bridge's working directory.
//!
//! Nothing is resolved until it is needed, and a failure is resolved again, so
//! a client started before Positron, or across a supervisor restart, never has
//! to reconnect. While no endpoint answers, the bridge answers by itself: the
//! handshake succeeds, the tool list is the real one, and every tool call
//! explains that Positron is not reachable.
//!
//! For as long as it runs, the bridge also holds the endpoint's presence
//! stream open, which is how the workspace knows which agents are connected.
//! The stream closes when the bridge exits, however it exits, and the bridge
//! reopens it wherever the endpoint moves.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use base64::Engine;
use bytes::Bytes;
use http_body_util::{BodyExt, Full};
use hyper::body::Incoming;
use hyper::header::{HeaderValue, AUTHORIZATION, CONTENT_TYPE, HOST, PROXY_AUTHORIZATION};
use hyper::{Method, Request, Response, StatusCode};
use hyper_util::rt::TokioIo;
use rmcp::model::{
    CallToolResult, DiscoverResult, InitializeRequestParams, InitializeResult, ListToolsResult,
};
use rmcp::ServerHandler;
use serde::Deserialize;
use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpStream;
use tokio::sync::{mpsc, Mutex};
use tokio::task::{JoinHandle, JoinSet};

use super::handler::{server_info, PositronMcpHandler, INSTRUCTIONS};
use super::listener::{CALLER_PATH_SEGMENT, MCP_PATH_PREFIX, PRESENCE_PATH_SUFFIX};
use super::{MCP_TOKEN_VAR, MCP_URL_VAR};

/// The index Positron keeps in the connections directory.
const INDEX_FILE: &str = "connections.json";

/// The version of the index and descriptors the bridge understands.
const CONNECTIONS_VERSION: u32 = 1;

/// The header carrying a pre-2026-07-28 protocol session.
const SESSION_HEADER: &str = "mcp-session-id";

/// The header naming the protocol version a request speaks.
const PROTOCOL_HEADER: &str = "mcp-protocol-version";

/// The header repeating a 2026-07-28 message's method, for routing.
const METHOD_HEADER: &str = "mcp-method";

/// The header repeating the tool, prompt, resource or task a 2026-07-28
/// request addresses, for routing.
const NAME_HEADER: &str = "mcp-name";

/// Where a 2026-07-28 request names its protocol version.
const META_PROTOCOL_VERSION: &str = "io.modelcontextprotocol/protocolVersion";

/// Where a 2026-07-28 request names its client.
const META_CLIENT_INFO: &str = "io.modelcontextprotocol/clientInfo";

/// The first protocol revision whose results carry `resultType`.
const RESULT_TYPE_VERSION: &str = "2026-07-28";

/// How long to wait for the listener to accept a connection. It is on
/// loopback, so a refusal is immediate and this only bounds a wedged one.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);

/// How long to spend ending the protocol session on the way out.
const CLOSE_TIMEOUT: Duration = Duration::from_secs(2);

/// How soon to look for the endpoint again after the presence stream ends.
const PRESENCE_RETRY_MIN: Duration = Duration::from_secs(1);

/// The longest the bridge waits between attempts to reopen the presence stream
/// while no endpoint answers.
const PRESENCE_RETRY_MAX: Duration = Duration::from_secs(30);

/// How the bridge was asked to find its workspace.
#[derive(Debug, Default, Clone)]
pub struct BridgeOptions {
    /// Positron's connections directory, holding `connections.json` and the
    /// descriptors it points at.
    pub connections: Option<PathBuf>,

    /// A workspace ID to use regardless of the environment and working
    /// directory, for clients whose working directory means nothing.
    pub workspace: Option<String>,
}

/// Serve MCP over stdin and stdout until stdin closes.
pub async fn run(options: BridgeOptions) -> std::io::Result<()> {
    let (tx, mut rx) = mpsc::unbounded_channel::<String>();

    // One writer, so that messages from concurrent requests never interleave
    // within a line.
    let writer = tokio::spawn(async move {
        let mut stdout = tokio::io::stdout();
        while let Some(line) = rx.recv().await {
            let written = async {
                stdout.write_all(line.as_bytes()).await?;
                stdout.write_all(b"\n").await?;
                stdout.flush().await
            };
            if let Err(e) = written.await {
                log::error!("Failed to write to stdout: {}", e);
                break;
            }
        }
    });

    let bridge = Arc::new(Bridge {
        link: Mutex::new(Link::new(Resolver::from_environment(options))),
        out: tx,
        presence: std::sync::Mutex::new(None),
    });

    let mut lines = BufReader::new(tokio::io::stdin()).lines();
    let mut requests = JoinSet::new();
    while let Some(line) = lines.next_line().await? {
        while requests.try_join_next().is_some() {}

        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let message: Value = match serde_json::from_str(line) {
            Ok(message) => message,
            Err(e) => {
                bridge.send(&error_response(
                    &Value::Null,
                    -32700,
                    &format!("Parse error: {}", e),
                ));
                continue;
            }
        };

        // The handshake, notifications, and responses to the server's own
        // requests are handled in order, since the server must see
        // `initialize` and `notifications/initialized` before anything that
        // follows them. Requests run concurrently, so a long execution does
        // not hold up a quick listing, or the cancellation meant to stop it.
        match (
            message.get("method").and_then(Value::as_str),
            message.get("id"),
        ) {
            (Some("initialize"), Some(_)) => bridge.initialize(message).await,
            (None, _) | (_, None) => bridge.notify(message).await,
            _ => {
                if let Some(info) = request_client_info(&message) {
                    bridge.link.lock().await.request_client_info = Some(info);
                }
                let bridge = bridge.clone();
                requests.spawn(async move { bridge.request(message).await });
            }
        }

        // Presence waits for the first message, which is where the client
        // says who it is.
        bridge.start_presence();
    }

    // Answer everything already asked before leaving.
    while requests.join_next().await.is_some() {}
    bridge.stop_presence().await;
    bridge.close().await;
    drop(bridge);
    let _ = writer.await;
    Ok(())
}

/// Why no endpoint is answering.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Offline {
    /// No workspace could be found for this client.
    NoWorkspace,

    /// A file in the connections directory exists but could not be read.
    Unreadable { path: PathBuf, reason: String },

    /// A workspace was found, but its endpoint did not answer.
    Unreachable { url: String, reason: String },
}

impl Offline {
    /// The code tool calls report.
    fn code(&self) -> &'static str {
        match self {
            Offline::NoWorkspace => "NO_WORKSPACE",
            Offline::Unreadable { .. } => "CONNECTIONS_UNREADABLE",
            Offline::Unreachable { .. } => "POSITRON_NOT_RUNNING",
        }
    }

    /// What the agent should tell the user.
    fn message(&self) -> String {
        match self {
            Offline::NoWorkspace => "No Positron workspace is open for this directory. Ask \
                 the user to open this folder in Positron with the 'ai.mcp.enabled' setting \
                 on, then try again; there is no need to reconnect."
                .to_string(),
            Offline::Unreadable { path, reason } => format!(
                "Could not read {} ({}). If this agent runs in a sandbox, ask the user to \
                 allow it to read that directory, then try again; there is no need to \
                 reconnect.",
                path.display(),
                reason
            ),
            Offline::Unreachable { url, reason } => format!(
                "Positron's MCP endpoint at {} is not reachable ({}): the workspace is \
                 closed, its MCP server is turned off, or something such as a sandbox is \
                 blocking the connection. Ask the user to open the workspace in Positron, \
                 then try again; there is no need to reconnect.",
                url, reason
            ),
        }
    }
}

/// A workspace's HTTP endpoint and the token it accepts.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Endpoint {
    host: String,
    port: u16,

    /// The endpoint's path, including any `/s/<session>` suffix.
    path: String,

    token: String,
}

impl Endpoint {
    /// Parse an endpoint URL, as Positron and `kcserver` publish it.
    fn parse(url: &str, token: &str) -> Option<Self> {
        let uri: hyper::Uri = url.parse().ok()?;
        if uri.scheme_str() != Some("http") {
            return None;
        }
        Some(Self {
            host: uri.host()?.to_string(),
            port: uri.port_u16()?,
            path: uri.path().to_string(),
            token: token.to_string(),
        })
    }

    fn url(&self) -> String {
        format!("http://{}:{}{}", self.host, self.port, self.path)
    }

    /// The workspace the endpoint belongs to.
    fn workspace_id(&self) -> Option<&str> {
        let rest = self.path.strip_prefix(MCP_PATH_PREFIX)?;
        let id = rest
            .split(CALLER_PATH_SEGMENT)
            .next()?
            .trim_end_matches('/');
        (!id.is_empty()).then_some(id)
    }

    /// The `/s/<session>` suffix naming the caller's own session, if any.
    fn caller_suffix(&self) -> Option<&str> {
        self.path
            .find(CALLER_PATH_SEGMENT)
            .map(|start| &self.path[start..])
    }

    /// The same endpoint with a caller's session named, if there is one.
    fn with_caller(mut self, suffix: Option<&str>) -> Self {
        if let Some(suffix) = suffix {
            self.path = format!("{}{}", self.path.trim_end_matches('/'), suffix);
        }
        self
    }
}

/// Positron's index of the workspaces registered on this machine.
#[derive(Deserialize)]
struct Index {
    version: u32,
    workspaces: HashMap<String, IndexEntry>,
}

/// One workspace in the index.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct IndexEntry {
    /// The descriptor holding the workspace's token.
    descriptor: PathBuf,

    /// The workspace's folders.
    #[serde(default)]
    folders: Vec<PathBuf>,

    /// When a window of the workspace was last active, as an ISO 8601 UTC
    /// timestamp, which sorts chronologically as text.
    #[serde(default)]
    last_active: Option<String>,
}

/// The parts of a workspace's descriptor the bridge reads.
#[derive(Deserialize)]
struct Descriptor {
    version: u32,
    url: String,
    token: String,
}

/// Finds the endpoint of the workspace this client belongs to.
struct Resolver {
    options: BridgeOptions,

    /// The endpoint published in the environment.
    environment: Option<Endpoint>,

    /// Whether the environment's endpoint has stopped answering, after which
    /// its workspace is looked up in the connections directory first.
    environment_stale: bool,

    /// The working directory, which chooses a workspace by its folders.
    working_dir: Option<PathBuf>,
}

impl Resolver {
    /// A resolver reading this process's environment and working directory.
    fn from_environment(options: BridgeOptions) -> Self {
        let environment = match (std::env::var(MCP_URL_VAR), std::env::var(MCP_TOKEN_VAR)) {
            (Ok(url), Ok(token)) => {
                let endpoint = Endpoint::parse(&url, &token);
                if endpoint.is_none() {
                    log::warn!(
                        "Ignoring {}, which is not an MCP endpoint: {}",
                        MCP_URL_VAR,
                        url
                    );
                }
                endpoint
            }
            _ => None,
        };
        Self {
            options,
            environment,
            environment_stale: false,
            working_dir: std::env::current_dir().ok(),
        }
    }

    /// The endpoint to use, given the one that just stopped answering.
    fn resolve(&mut self, stale: Option<&Endpoint>) -> Result<Endpoint, Offline> {
        if let Some(id) = self.options.workspace.clone() {
            return self.lookup(&id);
        }

        if let Some(environment) = self.environment.clone() {
            if stale == Some(&environment) {
                self.environment_stale = true;
            }
            if self.environment_stale {
                let moved = environment
                    .workspace_id()
                    .and_then(|id| self.lookup(id).ok());
                if let Some(moved) = moved {
                    return Ok(moved.with_caller(environment.caller_suffix()));
                }
            }
            return Ok(environment);
        }

        let id = self.workspace_for_working_dir()?;
        self.lookup(&id)
    }

    /// Read the connections index.
    fn index(&self) -> Result<Index, Offline> {
        let Some(dir) = self.options.connections.as_ref() else {
            return Err(Offline::NoWorkspace);
        };
        let path = dir.join(INDEX_FILE);
        let contents = read_connections_file(&path)?;
        match serde_json::from_str::<Index>(&contents) {
            Ok(index) if index.version == CONNECTIONS_VERSION => Ok(index),
            Ok(index) => {
                log::warn!(
                    "Ignoring {}, which is version {}; this bridge reads version {}",
                    path.display(),
                    index.version,
                    CONNECTIONS_VERSION
                );
                Err(Offline::NoWorkspace)
            }
            Err(e) => {
                log::warn!("Could not parse {}: {}", path.display(), e);
                Err(Offline::NoWorkspace)
            }
        }
    }

    /// A workspace's current endpoint, from its descriptor.
    fn lookup(&self, workspace_id: &str) -> Result<Endpoint, Offline> {
        let index = self.index()?;
        let entry = index
            .workspaces
            .get(workspace_id)
            .ok_or(Offline::NoWorkspace)?;
        let contents = read_connections_file(&entry.descriptor)?;
        let descriptor: Descriptor = serde_json::from_str(&contents).map_err(|e| {
            log::warn!("Could not parse {}: {}", entry.descriptor.display(), e);
            Offline::NoWorkspace
        })?;
        if descriptor.version != CONNECTIONS_VERSION {
            log::warn!(
                "Ignoring {}, which is version {}; this bridge reads version {}",
                entry.descriptor.display(),
                descriptor.version,
                CONNECTIONS_VERSION
            );
            return Err(Offline::NoWorkspace);
        }
        Endpoint::parse(&descriptor.url, &descriptor.token).ok_or(Offline::NoWorkspace)
    }

    /// The workspace whose folder most closely contains the working directory,
    /// or of two that list the same folder, the one used most recently.
    fn workspace_for_working_dir(&self) -> Result<String, Offline> {
        let working_dir = canonical(self.working_dir.as_ref().ok_or(Offline::NoWorkspace)?);
        let index = self.index()?;
        index
            .workspaces
            .into_iter()
            .filter_map(|(id, entry)| {
                entry
                    .folders
                    .iter()
                    .map(|folder| canonical(folder))
                    .filter(|folder| working_dir.starts_with(folder))
                    .map(|folder| folder.components().count())
                    .max()
                    .map(|depth| (depth, entry.last_active, id))
            })
            .max()
            .map(|(_, _, id)| id)
            .ok_or(Offline::NoWorkspace)
    }
}

/// Read a file in the connections directory. A missing file means nothing is
/// registered; any other failure, such as a sandbox denying the read, is its
/// own reason.
fn read_connections_file(path: &Path) -> Result<String, Offline> {
    std::fs::read_to_string(path).map_err(|e| {
        if e.kind() == std::io::ErrorKind::NotFound {
            log::debug!("Could not read {}: {}", path.display(), e);
            Offline::NoWorkspace
        } else {
            log::warn!("Could not read {}: {}", path.display(), e);
            Offline::Unreadable {
                path: path.to_path_buf(),
                reason: e.to_string(),
            }
        }
    })
}

/// A path with symbolic links resolved when it exists, so that `/tmp` and
/// `/private/tmp` compare equal; as given when it does not.
fn canonical(path: &Path) -> PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

/// The connection to the endpoint, shared by every request.
struct Link {
    resolver: Resolver,

    /// The endpoint in use, when one is answering.
    upstream: Option<Endpoint>,

    /// The protocol session the endpoint issued at the handshake.
    session_id: Option<String>,

    /// Counts connections, so a request that failed on one that has since
    /// been replaced retries on the replacement rather than replacing it again.
    generation: u64,

    /// The client's `initialize`, replayed to every endpoint the bridge
    /// connects to so that the server hears the client's own name.
    handshake: Option<Value>,

    /// Whether the client has sent `notifications/initialized`.
    initialized: bool,

    /// The protocol version the handshake settled on.
    protocol_version: Option<String>,

    /// The client's name and version as a 2026-07-28 request carries them,
    /// for a client that never sends `initialize`.
    request_client_info: Option<ClientInfo>,

    /// Why the last attempt to connect failed.
    offline: Offline,
}

impl Link {
    fn new(resolver: Resolver) -> Self {
        Self {
            resolver,
            upstream: None,
            session_id: None,
            generation: 0,
            handshake: None,
            initialized: false,
            protocol_version: None,
            request_client_info: None,
            offline: Offline::NoWorkspace,
        }
    }

    /// Find an endpoint and, once the client has shaken hands, shake hands with
    /// it on the client's behalf.
    ///
    /// The endpoint that was in use is taken as stale, so resolution can move
    /// past it. `out` receives the handshake's reply when the client is waiting
    /// for one; a replayed handshake's reply is the server's business.
    ///
    /// Returns whether the client has been answered.
    async fn connect(&mut self, out: Option<&Output>) -> bool {
        let mut stale = self.upstream.take();
        self.session_id = None;

        for _ in 0..2 {
            let endpoint = match self.resolver.resolve(stale.as_ref()) {
                Ok(endpoint) => endpoint,
                Err(offline) => {
                    self.offline = offline;
                    return false;
                }
            };

            let Some(handshake) = self.handshake.clone() else {
                // A 2026-07-28 client has no handshake; its requests stand on
                // their own.
                self.connected(endpoint);
                return false;
            };

            let mut version = None;
            let outcome = post(&endpoint, None, None, &handshake, &mut |message| {
                if let Some(v) = message.pointer("/result/protocolVersion") {
                    version = v.as_str().map(str::to_string);
                }
                if let Some(out) = out {
                    let _ = out.send(message.to_string());
                }
            })
            .await;

            match outcome.status {
                Status::Done => {
                    self.protocol_version = version.or(self.protocol_version.take());
                    self.session_id = outcome.session_id;
                    if self.initialized {
                        let initialized =
                            json!({ "jsonrpc": "2.0", "method": "notifications/initialized" });
                        self.post_notification(&endpoint, &initialized).await;
                    }
                    self.connected(endpoint);
                    return outcome.answered;
                }
                Status::Refused(reason) => {
                    log::info!("Positron's MCP endpoint did not answer: {}", reason);
                    self.offline = Offline::Unreachable {
                        url: endpoint.url(),
                        reason,
                    };
                    stale = Some(endpoint);
                }
                Status::Failed(reason) => {
                    log::warn!("Positron's MCP endpoint refused the handshake: {}", reason);
                    self.offline = Offline::Unreachable {
                        url: endpoint.url(),
                        reason,
                    };
                    return outcome.answered;
                }
            }
        }

        false
    }

    /// Who the client says it is, from its handshake or its requests.
    fn client_info(&self) -> Option<ClientInfo> {
        self.handshake
            .as_ref()
            .and_then(|handshake| handshake.pointer("/params/clientInfo"))
            .and_then(ClientInfo::from_json)
            .or_else(|| self.request_client_info.clone())
    }

    /// Adopt an endpoint that answered.
    fn connected(&mut self, endpoint: Endpoint) {
        log::info!(
            "Relaying to Positron workspace {} at {}:{}",
            endpoint.workspace_id().unwrap_or("?"),
            endpoint.host,
            endpoint.port
        );
        self.upstream = Some(endpoint);
        self.generation += 1;
    }

    /// Send a notification, which expects no reply, on the current session.
    async fn post_notification(&self, endpoint: &Endpoint, message: &Value) {
        let outcome = post(
            endpoint,
            self.session_id.as_deref(),
            self.protocol_version.as_deref(),
            message,
            &mut |_| {},
        )
        .await;
        if let Status::Refused(reason) | Status::Failed(reason) = outcome.status {
            log::debug!("Dropped a notification: {}", reason);
        }
    }
}

/// Where lines for stdout go.
type Output = mpsc::UnboundedSender<String>;

/// The bridge: the link to the endpoint and the way back to the client.
struct Bridge {
    link: Mutex<Link>,
    out: Output,

    /// The presence keeper, once started; stopped as the bridge leaves.
    presence: std::sync::Mutex<Option<JoinHandle<()>>>,
}

impl Bridge {
    /// Write a message to the client.
    fn send(&self, message: &Value) {
        let _ = self.out.send(message.to_string());
    }

    /// Relay the client's `initialize`, or answer it here when no endpoint is
    /// answering.
    async fn initialize(&self, message: Value) {
        let mut link = self.link.lock().await;
        link.handshake = Some(message.clone());
        link.initialized = false;
        link.protocol_version = None;
        if link.connect(Some(&self.out)).await {
            return;
        }
        let offline = link.offline.clone();
        if let Some(reply) = offline_reply(&message, &offline, &mut link.protocol_version) {
            self.send(&reply);
        }
    }

    /// Relay a notification, or a response to a request of the server's; the
    /// server answers neither. Dropped when no endpoint is answering: nothing
    /// is waiting on it, and `notifications/initialized` is replayed on
    /// connect.
    async fn notify(&self, message: Value) {
        let mut link = self.link.lock().await;
        if message.get("method").and_then(Value::as_str) == Some("notifications/initialized") {
            link.initialized = true;
        }
        if let Some(endpoint) = link.upstream.clone() {
            link.post_notification(&endpoint, &message).await;
        }
    }

    /// Relay a request, connecting first if need be, and make sure the client
    /// gets exactly one answer.
    async fn request(&self, message: Value) {
        let id = message.get("id").cloned().unwrap_or(Value::Null);

        for _ in 0..2 {
            let (endpoint, session_id, protocol_version, generation) = {
                let mut link = self.link.lock().await;
                if link.upstream.is_none() {
                    link.connect(None).await;
                }
                let Some(endpoint) = link.upstream.clone() else {
                    break;
                };
                (
                    endpoint,
                    link.session_id.clone(),
                    request_protocol_version(&message).or(link.protocol_version.clone()),
                    link.generation,
                )
            };

            let outcome = post(
                &endpoint,
                session_id.as_deref(),
                protocol_version.as_deref(),
                &message,
                &mut |reply| self.send(&reply),
            )
            .await;

            match outcome.status {
                Status::Done if outcome.answered || message.get("id").is_none() => return,
                Status::Done => {
                    self.send(&error_response(
                        &id,
                        -32603,
                        "Positron's MCP endpoint closed the response without answering.",
                    ));
                    return;
                }
                // The request never reached a tool, so it is safe to send
                // again once the link has been re-established.
                Status::Refused(reason) => {
                    log::info!("Positron's MCP endpoint did not answer: {}", reason);
                    let mut link = self.link.lock().await;
                    if link.generation == generation {
                        link.offline = Offline::Unreachable {
                            url: endpoint.url(),
                            reason,
                        };
                        link.connect(None).await;
                    }
                }
                // The request may have run, so it must not run twice.
                Status::Failed(reason) => {
                    if !outcome.answered {
                        self.send(&error_response(&id, -32603, &reason));
                    }
                    return;
                }
            }
        }

        let mut link = self.link.lock().await;
        let offline = link.offline.clone();
        if let Some(reply) = offline_reply(&message, &offline, &mut link.protocol_version) {
            self.send(&reply);
        }
    }

    /// Start holding the presence stream, if that has not already begun.
    fn start_presence(self: &Arc<Self>) {
        let mut presence = self.presence.lock().unwrap();
        if presence.is_none() {
            *presence = Some(tokio::spawn(self.clone().keep_presence()));
        }
    }

    /// Stop holding the presence stream, which takes the client off the
    /// workspace's list at once rather than when the process exits.
    async fn stop_presence(&self) {
        let keeper = self.presence.lock().unwrap().take();
        if let Some(keeper) = keeper {
            keeper.abort();
            let _ = keeper.await;
        }
    }

    /// Hold the endpoint's presence stream open for the life of the bridge,
    /// following the endpoint wherever it moves.
    ///
    /// Connects if no request has yet, so a client that sits idle is still
    /// listed, and a client started before Positron appears once Positron
    /// does. When the stream ends, the endpoint it was held on is taken as
    /// stale and resolved again.
    async fn keep_presence(self: Arc<Self>) {
        let mut stale = None;
        let mut delay = PRESENCE_RETRY_MIN;
        loop {
            let target = {
                let mut link = self.link.lock().await;
                if link.upstream.is_none() || stale == Some(link.generation) {
                    link.connect(None).await;
                }
                let generation = link.generation;
                let client_info = link.client_info();
                let working_dir = link.resolver.working_dir.clone();
                link.upstream
                    .clone()
                    .map(|endpoint| (endpoint, generation, client_info, working_dir))
            };

            let held = match &target {
                Some((endpoint, _, client_info, working_dir)) => {
                    hold_presence(endpoint, client_info.as_ref(), working_dir.as_deref()).await
                }
                None => false,
            };
            stale = target.map(|(_, generation, _, _)| generation);

            // A stream that was held ended because the server went away, which
            // is usually a moment's work; one that could not be opened is
            // retried less and less often.
            let wait = if held { PRESENCE_RETRY_MIN } else { delay };
            delay = if held {
                PRESENCE_RETRY_MIN
            } else {
                (delay * 2).min(PRESENCE_RETRY_MAX)
            };
            tokio::time::sleep(wait).await;
        }
    }

    /// End the protocol session, if there is one, as the client goes away.
    async fn close(&self) {
        let link = self.link.lock().await;
        let (Some(endpoint), Some(session_id)) = (&link.upstream, &link.session_id) else {
            return;
        };
        let request = base_request(Method::DELETE, endpoint)
            .header(SESSION_HEADER, session_id)
            .body(Full::new(Bytes::new()));
        if let Ok(request) = request {
            let _ = tokio::time::timeout(CLOSE_TIMEOUT, send(endpoint, request)).await;
        }
    }
}

/// How a relayed message fared.
enum Status {
    /// The endpoint accepted it.
    Done,

    /// It never reached a handler: nothing listening, a bad token, an unknown
    /// session. Safe to send again elsewhere.
    Refused(String),

    /// It reached the server, which may have acted on it.
    Failed(String),
}

/// The result of relaying one message.
struct Outcome {
    status: Status,

    /// Whether a reply to the message itself was delivered.
    answered: bool,

    /// The protocol session the server issued, if it issued one.
    session_id: Option<String>,
}

/// POST one message to an endpoint, delivering every message that comes back
/// as it arrives.
async fn post(
    endpoint: &Endpoint,
    session_id: Option<&str>,
    protocol_version: Option<&str>,
    message: &Value,
    deliver: &mut (dyn FnMut(Value) + Send),
) -> Outcome {
    let id = message.get("id").cloned();
    let mut answered = false;
    let mut deliver = |reply: Value| {
        if id.is_some() && reply.get("id") == id.as_ref() {
            answered = true;
        }
        deliver(reply);
    };

    let mut builder = base_request(Method::POST, endpoint)
        .header(CONTENT_TYPE, "application/json")
        .header(hyper::header::ACCEPT, "application/json, text/event-stream");
    if let Some(session_id) = session_id {
        builder = builder.header(SESSION_HEADER, session_id);
    }
    if let Some(version) = protocol_version {
        builder = builder.header(PROTOCOL_HEADER, version);
    }
    if let Some(method) = message.get("method").and_then(Value::as_str) {
        builder = builder.header(METHOD_HEADER, method);
        if let Some(name) = routing_name(method, message.get("params")) {
            builder = builder.header(NAME_HEADER, header_value(name));
        }
    }
    let request = match builder.body(Full::new(Bytes::from(message.to_string()))) {
        Ok(request) => request,
        Err(e) => {
            return Outcome {
                status: Status::Failed(format!("Could not build the request: {}", e)),
                answered,
                session_id: None,
            }
        }
    };

    let response = match send(endpoint, request).await {
        Ok(response) => response,
        Err(status) => {
            return Outcome {
                status,
                answered,
                session_id: None,
            }
        }
    };

    let status = response.status();
    let issued_session = response
        .headers()
        .get(SESSION_HEADER)
        .and_then(|value| value.to_str().ok())
        .map(str::to_string);
    let is_stream = response
        .headers()
        .get(CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| value.starts_with("text/event-stream"));

    // Refusals from the listener and from the protocol layer's session check
    // happen before any tool is reached. A 2026-07-28 request for an unknown
    // method is also answered 404, but with a reply to the request. The
    // listener never answers 407 or 502 itself, so those come from a proxy.
    // A 407 means the proxy did not forward the request; a 502 may follow one
    // it forwarded, so it is a refusal only for the handshake, which runs
    // nothing.
    let handshake = message.get("method").and_then(Value::as_str) == Some("initialize");
    if matches!(
        status,
        StatusCode::UNAUTHORIZED
            | StatusCode::FORBIDDEN
            | StatusCode::NOT_FOUND
            | StatusCode::SERVICE_UNAVAILABLE
            | StatusCode::PROXY_AUTHENTICATION_REQUIRED
    ) || (handshake && status == StatusCode::BAD_GATEWAY)
    {
        let body = read_body(response.into_body()).await.unwrap_or_default();
        if let Ok(reply) = serde_json::from_str::<Value>(&body) {
            if id.is_some() && reply.get("id") == id.as_ref() {
                deliver(reply);
                return Outcome {
                    status: Status::Done,
                    answered,
                    session_id: issued_session,
                };
            }
        }
        return Outcome {
            // The first line only, since a proxy may answer with a whole page.
            status: Status::Refused(format!(
                "{}: {}",
                status,
                body.trim().lines().next().unwrap_or_default()
            )),
            answered,
            session_id: None,
        };
    }

    let body = response.into_body();
    let result = if is_stream {
        read_events(body, &mut deliver).await
    } else {
        read_body(body).await.map(|text| {
            if let Ok(reply) = serde_json::from_str::<Value>(&text) {
                deliver(reply);
            } else if !text.trim().is_empty() && !status.is_success() {
                log::warn!(
                    "Positron's MCP endpoint answered {}: {}",
                    status,
                    text.trim()
                );
            }
        })
    };

    let status = match result {
        Err(e) => Status::Failed(format!(
            "The connection to Positron was lost while the request was in progress, \
             so it may or may not have run: {}",
            e
        )),
        Ok(()) if status.is_success() => Status::Done,
        Ok(()) => Status::Failed(format!("Positron's MCP endpoint answered {}", status)),
    };
    Outcome {
        status,
        answered,
        session_id: issued_session,
    }
}

/// A client's name and version, from its MCP `clientInfo`.
#[derive(Debug, Clone, PartialEq, Eq)]
struct ClientInfo {
    name: String,
    version: Option<String>,
}

impl ClientInfo {
    fn from_json(value: &Value) -> Option<Self> {
        Some(Self {
            name: value.get("name")?.as_str()?.to_string(),
            version: value
                .get("version")
                .and_then(Value::as_str)
                .map(str::to_string),
        })
    }
}

/// The client a 2026-07-28 request names for itself.
fn request_client_info(message: &Value) -> Option<ClientInfo> {
    ClientInfo::from_json(message.get("params")?.get("_meta")?.get(META_CLIENT_INFO)?)
}

/// Open an endpoint's presence stream and hold it until it ends.
///
/// Returns whether the stream was opened, as opposed to refused.
async fn hold_presence(
    endpoint: &Endpoint,
    client_info: Option<&ClientInfo>,
    working_dir: Option<&Path>,
) -> bool {
    let mut query = vec![("pid", std::process::id().to_string())];
    if let Some(info) = client_info {
        query.push(("name", info.name.clone()));
        if let Some(version) = &info.version {
            query.push(("version", version.clone()));
        }
    }
    if let Some(dir) = working_dir {
        query.push(("cwd", dir.to_string_lossy().to_string()));
    }
    let query: Vec<String> = query
        .into_iter()
        .map(|(key, value)| {
            format!(
                "{}={}",
                key,
                percent_encoding::utf8_percent_encode(&value, percent_encoding::NON_ALPHANUMERIC)
            )
        })
        .collect();
    let path = format!(
        "{}{}?{}",
        endpoint.path.trim_end_matches('/'),
        PRESENCE_PATH_SUFFIX,
        query.join("&")
    );

    let request = Request::builder()
        .method(Method::GET)
        .uri(path)
        .header(HOST, format!("{}:{}", endpoint.host, endpoint.port))
        .header(AUTHORIZATION, format!("Bearer {}", endpoint.token))
        .header(hyper::header::ACCEPT, "text/event-stream")
        .body(Full::new(Bytes::new()));
    let Ok(request) = request else {
        return false;
    };
    let response = match send(endpoint, request).await {
        Ok(response) => response,
        Err(Status::Refused(reason) | Status::Failed(reason)) => {
            log::debug!("Could not open the presence stream: {}", reason);
            return false;
        }
        Err(Status::Done) => return false,
    };
    if response.status() != StatusCode::OK {
        log::debug!("The presence stream was refused: {}", response.status());
        return false;
    }

    log::debug!("Holding the presence stream");
    let mut body = response.into_body();
    while let Some(frame) = body.frame().await {
        if frame.is_err() {
            break;
        }
    }
    log::debug!("The presence stream ended");
    true
}

/// A request to an endpoint with the headers every request carries.
fn base_request(method: Method, endpoint: &Endpoint) -> http::request::Builder {
    Request::builder()
        .method(method)
        .uri(endpoint.path.as_str())
        .header(HOST, format!("{}:{}", endpoint.host, endpoint.port))
        .header(AUTHORIZATION, format!("Bearer {}", endpoint.token))
}

/// Send a request over a fresh loopback connection, or through a loopback
/// proxy when no direct connection can be made.
///
/// A connection that cannot be made is a refusal; a request that cannot be
/// delivered over one that was made may have been read, so it is a failure.
async fn send(
    endpoint: &Endpoint,
    request: Request<Full<Bytes>>,
) -> Result<Response<Incoming>, Status> {
    send_via(endpoint, request, loopback_proxy()).await
}

async fn send_via(
    endpoint: &Endpoint,
    mut request: Request<Full<Bytes>>,
    proxy: Option<Proxy>,
) -> Result<Response<Incoming>, Status> {
    let stream = match connect(&endpoint.host, endpoint.port).await {
        Ok(stream) => stream,
        Err(direct) => {
            let Some(proxy) = proxy else {
                return Err(Status::Refused(direct));
            };
            log::debug!(
                "Could not connect to {}:{} ({}); trying the proxy at {}:{}",
                endpoint.host,
                endpoint.port,
                direct,
                proxy.host,
                proxy.port
            );
            let stream = connect(&proxy.host, proxy.port).await.map_err(|e| {
                Status::Refused(format!(
                    "{}; the proxy at {}:{}: {}",
                    direct, proxy.host, proxy.port, e
                ))
            })?;
            if let Some(credentials) = proxy.authorization {
                request
                    .headers_mut()
                    .insert(PROXY_AUTHORIZATION, credentials);
            }
            // A proxy takes the target from the request line.
            *request.uri_mut() = format!(
                "http://{}:{}{}",
                endpoint.host,
                endpoint.port,
                request.uri()
            )
            .parse()
            .map_err(|e| Status::Refused(format!("Could not address the proxy: {}", e)))?;
            stream
        }
    };
    let (mut sender, connection) = hyper::client::conn::http1::handshake(TokioIo::new(stream))
        .await
        .map_err(|e| Status::Refused(e.to_string()))?;
    tokio::spawn(async move {
        if let Err(e) = connection.await {
            log::debug!("MCP relay connection ended: {}", e);
        }
    });
    sender
        .send_request(request)
        .await
        .map_err(|e| Status::Failed(format!("Could not deliver the request to Positron: {}", e)))
}

async fn connect(host: &str, port: u16) -> Result<TcpStream, String> {
    match tokio::time::timeout(CONNECT_TIMEOUT, TcpStream::connect((host, port))).await {
        Ok(Ok(stream)) => Ok(stream),
        Ok(Err(e)) => Err(e.to_string()),
        Err(_) => Err("timed out connecting".to_string()),
    }
}

/// A loopback HTTP proxy, with the `Proxy-Authorization` its URL's
/// credentials call for.
#[derive(Debug, PartialEq)]
struct Proxy {
    host: String,
    port: u16,
    authorization: Option<HeaderValue>,
}

/// The HTTP proxy in the environment, if it is on loopback.
///
/// A sandbox that blocks loopback connections typically lets them through a
/// proxy of its own on loopback. A proxy elsewhere could not reach this
/// machine's loopback, and must not be handed the endpoint's token.
/// `NO_PROXY` is not consulted: the proxy is used only once a direct
/// connection has already failed.
fn loopback_proxy() -> Option<Proxy> {
    ["http_proxy", "HTTP_PROXY", "all_proxy", "ALL_PROXY"]
        .iter()
        .filter_map(|var| std::env::var(var).ok())
        .find(|value| !value.is_empty())
        .and_then(|url| parse_loopback_proxy(&url))
}

fn parse_loopback_proxy(url: &str) -> Option<Proxy> {
    let uri: hyper::Uri = url.parse().ok()?;
    if uri.scheme_str().is_some_and(|scheme| scheme != "http") {
        return None;
    }
    let host = uri.host()?.trim_start_matches('[').trim_end_matches(']');
    let loopback = host.eq_ignore_ascii_case("localhost")
        || host
            .parse::<std::net::IpAddr>()
            .is_ok_and(|ip| ip.is_loopback());
    if !loopback {
        return None;
    }
    let authorization = match uri.authority()?.as_str().rsplit_once('@') {
        Some((userinfo, _)) => {
            let (user, password) = userinfo.split_once(':').unwrap_or((userinfo, ""));
            let decode = |s| percent_encoding::percent_decode_str(s).decode_utf8_lossy();
            let credentials = format!("{}:{}", decode(user), decode(password));
            let encoded = base64::engine::general_purpose::STANDARD.encode(credentials);
            let mut value = HeaderValue::from_str(&format!("Basic {}", encoded)).ok()?;
            value.set_sensitive(true);
            Some(value)
        }
        None => None,
    };
    Some(Proxy {
        host: host.to_string(),
        port: uri.port_u16().unwrap_or(1080),
        authorization,
    })
}

/// Read a whole response body as text.
async fn read_body(body: Incoming) -> Result<String, hyper::Error> {
    let bytes = body.collect().await?.to_bytes();
    Ok(String::from_utf8_lossy(&bytes).to_string())
}

/// Read a server-sent event stream, delivering each event's message as soon as
/// the event is complete, so progress notifications arrive while a tool runs.
async fn read_events(
    mut body: Incoming,
    deliver: &mut (dyn FnMut(Value) + Send),
) -> Result<(), hyper::Error> {
    let mut buffer = String::new();
    while let Some(frame) = body.frame().await {
        let Ok(data) = frame?.into_data() else {
            continue;
        };
        buffer.push_str(&String::from_utf8_lossy(&data).replace('\r', ""));
        while let Some(end) = buffer.find("\n\n") {
            let event: String = buffer.drain(..end + 2).collect();
            deliver_event(&event, deliver);
        }
    }
    deliver_event(&buffer, deliver);
    Ok(())
}

/// Deliver the message carried by one event, if it carries one. Priming events
/// carry no data, and comments and IDs are no concern of the client's.
fn deliver_event(event: &str, deliver: &mut (dyn FnMut(Value) + Send)) {
    let data: Vec<&str> = event
        .lines()
        .filter_map(|line| line.strip_prefix("data:"))
        .map(|data| data.strip_prefix(' ').unwrap_or(data))
        .collect();
    if data.is_empty() {
        return;
    }
    match serde_json::from_str(&data.join("\n")) {
        Ok(message) => deliver(message),
        Err(e) => log::debug!("Ignoring an event that is not a JSON-RPC message: {}", e),
    }
}

/// The protocol version a 2026-07-28 request names for itself.
fn request_protocol_version(message: &Value) -> Option<String> {
    message
        .get("params")?
        .get("_meta")?
        .get(META_PROTOCOL_VERSION)?
        .as_str()
        .map(str::to_string)
}

/// What a request's `Mcp-Name` header repeats from its params, if its method
/// has one.
fn routing_name<'a>(method: &str, params: Option<&'a Value>) -> Option<&'a str> {
    let key = match method {
        "tools/call" | "prompts/get" => "name",
        "resources/read" | "resources/subscribe" | "resources/unsubscribe" => "uri",
        "tasks/get" | "tasks/update" | "tasks/cancel" => "taskId",
        _ => return None,
    };
    params?.get(key)?.as_str()
}

/// A value as a header carries it: as is when it is printable ASCII without
/// surrounding whitespace, otherwise Base64 in the `=?base64?...?=` wrapper.
fn header_value(value: &str) -> String {
    use base64::{prelude::BASE64_STANDARD, Engine};
    let plain = value.bytes().all(|b| (0x20..=0x7e).contains(&b))
        && value.trim_matches([' ', '\t']) == value
        && !(value.starts_with("=?base64?") && value.ends_with("?="));
    if plain {
        value.to_string()
    } else {
        format!("=?base64?{}?=", BASE64_STANDARD.encode(value))
    }
}

/// A JSON-RPC error response.
fn error_response(id: &Value, code: i64, message: &str) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": message } })
}

/// Answers the handshake the way the real server would, with instructions
/// saying why it is not the real server.
struct OfflineServer(String);

impl ServerHandler for OfflineServer {
    fn get_info(&self) -> InitializeResult {
        server_info(self.0.clone())
    }
}

/// Answer a request with no endpoint to relay it to.
///
/// The handshake and the tool list are answered as the server would answer
/// them, so the client sees the same tools whether or not Positron is up and
/// has nothing to reconnect once it is; tool calls say what the user has to do.
fn offline_reply(
    message: &Value,
    offline: &Offline,
    protocol_version: &mut Option<String>,
) -> Option<Value> {
    let id = message.get("id")?;
    let server = OfflineServer(format!(
        "{}\n\nPositron is not reachable right now. {}",
        INSTRUCTIONS,
        offline.message()
    ));

    let result = match message.get("method").and_then(Value::as_str) {
        Some("initialize") => {
            let params: InitializeRequestParams =
                match serde_json::from_value(message.get("params").cloned().unwrap_or_default()) {
                    Ok(params) => params,
                    Err(e) => return Some(error_response(id, -32602, &e.to_string())),
                };
            match server.negotiate_initialize(&params) {
                Ok(result) => {
                    *protocol_version = Some(result.protocol_version.to_string());
                    serde_json::to_value(result)
                }
                Err(e) => return Some(error_response(id, e.code.0 as i64, &e.message)),
            }
        }
        Some("server/discover") => serde_json::to_value(DiscoverResult::from_server_info(
            server.supported_protocol_versions().into_owned(),
            server.get_info(),
        )),
        Some("tools/list") => serde_json::to_value(ListToolsResult::with_all_items(
            PositronMcpHandler::tool_list(),
        )),
        Some("tools/call") => serde_json::to_value(CallToolResult::structured_error(json!({
            "status": "error",
            "code": offline.code(),
            "message": offline.message(),
        }))),
        Some("ping") => Ok(json!({})),
        _ => return Some(error_response(id, -32603, &offline.message())),
    };

    let mut result = match result {
        Ok(result) => result,
        Err(e) => return Some(error_response(id, -32603, &e.to_string())),
    };
    // Results name their type only from 2026-07-28 on.
    let version = request_protocol_version(message).or(protocol_version.clone());
    if version.is_none_or(|v| v.as_str() < RESULT_TYPE_VERSION) {
        if let Some(object) = result.as_object_mut() {
            object.remove("resultType");
        }
    }
    Some(json!({ "jsonrpc": "2.0", "id": id, "result": result }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn endpoints_name_their_workspace_and_caller() {
        let endpoint = Endpoint::parse(
            "http://127.0.0.1:4567/mcp/w/my-project-h7k2qa/s/python-1",
            "t",
        )
        .unwrap();
        assert_eq!(endpoint.port, 4567);
        assert_eq!(endpoint.workspace_id(), Some("my-project-h7k2qa"));
        assert_eq!(endpoint.caller_suffix(), Some("/s/python-1"));

        let moved = Endpoint::parse("http://127.0.0.1:9999/mcp/w/my-project-h7k2qa", "u")
            .unwrap()
            .with_caller(endpoint.caller_suffix());
        assert_eq!(moved.path, "/mcp/w/my-project-h7k2qa/s/python-1");

        assert!(Endpoint::parse("https://127.0.0.1:1/mcp/w/x", "t").is_none());
    }

    #[test]
    fn events_are_delivered_whole() {
        let mut delivered = Vec::new();
        let mut deliver = |message: Value| delivered.push(message);
        deliver_event("id: 0\nretry: 3000\ndata:\n\n", &mut deliver);
        deliver_event("event: message\ndata: {\"id\":1}\n\n", &mut deliver);
        assert_eq!(delivered, vec![json!({ "id": 1 })]);
    }

    #[test]
    fn header_values_are_wrapped_when_they_cannot_travel_bare() {
        assert_eq!(header_value("list_sessions"), "list_sessions");
        assert_eq!(header_value("file:///a b.R"), "file:///a b.R");
        assert_eq!(header_value(" x"), "=?base64?IHg=?=");
        assert_eq!(header_value("é"), "=?base64?w6k=?=");
    }

    #[test]
    fn offline_calls_explain_themselves() {
        let mut version = None;
        let call = json!({ "jsonrpc": "2.0", "id": 7, "method": "tools/call",
                           "params": { "name": "list_sessions" } });
        let reply = offline_reply(&call, &Offline::NoWorkspace, &mut version).unwrap();
        assert_eq!(reply["id"], 7);
        assert_eq!(reply["result"]["isError"], true);
        assert_eq!(reply["result"]["structuredContent"]["code"], "NO_WORKSPACE");
        assert!(reply["result"].get("resultType").is_none());

        let notification = json!({ "jsonrpc": "2.0", "method": "notifications/cancelled" });
        assert!(offline_reply(&notification, &Offline::NoWorkspace, &mut version).is_none());
    }

    #[test]
    fn only_loopback_proxies_are_used() {
        let local = |host: &str, port| {
            Some(Proxy {
                host: host.to_string(),
                port,
                authorization: None,
            })
        };
        assert_eq!(
            parse_loopback_proxy("http://127.0.0.1:8099"),
            local("127.0.0.1", 8099)
        );
        assert_eq!(
            parse_loopback_proxy("http://localhost:8099/"),
            local("localhost", 8099)
        );
        assert_eq!(
            parse_loopback_proxy("localhost:8099"),
            local("localhost", 8099)
        );
        assert_eq!(
            parse_loopback_proxy("http://[::1]:3128"),
            local("::1", 3128)
        );
        assert_eq!(parse_loopback_proxy("http://proxy.corp.example:8080"), None);
        assert_eq!(parse_loopback_proxy("http://10.0.0.1:8080"), None);
        assert_eq!(parse_loopback_proxy("socks5://127.0.0.1:1080"), None);
    }

    #[test]
    fn proxy_credentials_become_proxy_authorization() {
        let proxy = parse_loopback_proxy("http://srt.abc:p%40ss@127.0.0.1:8099").unwrap();
        assert_eq!((proxy.host.as_str(), proxy.port), ("127.0.0.1", 8099));
        // base64("srt.abc:p@ss")
        assert_eq!(proxy.authorization.unwrap(), "Basic c3J0LmFiYzpwQHNz");
    }

    /// A proxy that answers one request with `reply` and hands back the
    /// request it received.
    async fn fake_proxy(reply: &'static str) -> (u16, JoinHandle<String>) {
        use tokio::io::AsyncReadExt;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let handle = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut received = Vec::new();
            let mut buffer = [0u8; 1024];
            while !received.windows(4).any(|w| w == b"\r\n\r\n") {
                let n = stream.read(&mut buffer).await.unwrap();
                if n == 0 {
                    break;
                }
                received.extend_from_slice(&buffer[..n]);
            }
            stream.write_all(reply.as_bytes()).await.unwrap();
            String::from_utf8_lossy(&received).to_string()
        });
        (port, handle)
    }

    async fn dead_endpoint() -> Endpoint {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        drop(listener);
        Endpoint::parse(&format!("http://127.0.0.1:{}/mcp/w/x", port), "secret").unwrap()
    }

    #[tokio::test]
    async fn unreachable_endpoints_are_tried_through_the_proxy() {
        let endpoint = dead_endpoint().await;
        let request = || {
            base_request(Method::GET, &endpoint)
                .body(Full::new(Bytes::new()))
                .unwrap()
        };

        assert!(matches!(
            send_via(&endpoint, request(), None).await,
            Err(Status::Refused(_))
        ));

        let proxy_at = |port| parse_loopback_proxy(&format!("http://user:pass@127.0.0.1:{}", port));

        let (port, proxy) = fake_proxy("HTTP/1.1 200 OK\r\ncontent-length: 0\r\n\r\n").await;
        let response = send_via(&endpoint, request(), proxy_at(port))
            .await
            .ok()
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let received = proxy.await.unwrap();
        assert!(
            received.starts_with(&format!("GET {} HTTP/1.1", endpoint.url())),
            "{}",
            received
        );
        assert!(
            received.contains("\r\nauthorization: Bearer secret"),
            "{}",
            received
        );
        // base64("user:pass")
        assert!(
            received.contains("proxy-authorization: Basic dXNlcjpwYXNz"),
            "{}",
            received
        );
    }

    /// A refusal is sent again, so only statuses that mean nothing ran may
    /// be refusals.
    #[tokio::test]
    async fn proxy_errors_are_refusals_only_when_nothing_ran() {
        let bad_gateway = "HTTP/1.1 502 Bad Gateway\r\ncontent-length: 0\r\n\r\n";
        let auth_required =
            "HTTP/1.1 407 Proxy Authentication Required\r\ncontent-length: 0\r\n\r\n";
        for (reply, method, refused) in [
            (bad_gateway, "initialize", true),
            (bad_gateway, "tools/call", false),
            (auth_required, "tools/call", true),
        ] {
            let (port, _) = fake_proxy(reply).await;
            let endpoint =
                Endpoint::parse(&format!("http://127.0.0.1:{}/mcp/w/x", port), "secret").unwrap();
            let message = json!({ "jsonrpc": "2.0", "id": 1, "method": method });
            let outcome = post(&endpoint, None, None, &message, &mut |_| {}).await;
            assert_eq!(
                matches!(outcome.status, Status::Refused(_)),
                refused,
                "{} to {}",
                reply.lines().next().unwrap(),
                method
            );
        }
    }
}
