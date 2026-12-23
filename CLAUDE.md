# CLAUDE.md

This file provides guidance to Claude Code (claude.ai/code) when working with code in this repository.

## Project Overview

Kallichore is a headless Jupyter kernel supervisor written in Rust that provides HTTP and WebSocket APIs for managing Jupyter kernel sessions. It serves as a bridge between frontend applications (like Positron IDE) and Jupyter kernels, handling session lifecycle, message routing, and kernel supervision.

## Tech Stack

- **Language**: Rust (Edition 2021, minimum version 1.88)
- **Architecture**: Multi-crate workspace with auto-generated API layer
- **Protocols**: Jupyter Protocol, WebSocket, ZeroMQ messaging
- **Authentication**: Bearer token with HMAC message signing

## Development Commands

### Building
```bash
cargo build              # Debug build
cargo build --release    # Release build
cargo clean             # Clean build artifacts
```

### Running the Server
```bash
export RUST_LOG=trace    # Optional: detailed logging
./target/debug/kcserver [--port PORT] [--token TOKEN_FILE]
```

### API Development
```bash
./scripts/regen-api.sh   # Regenerate API client/server from OpenAPI spec
```

**Important**: When regenerating API code, manual edits are preserved using `--- Start/End Kallichore ---` comment blocks.

### Testing
```bash
cargo test               # Run all tests
cargo test --package kcserver  # Test specific crate
```

## Architecture

### Workspace Structure
- **`kcserver/`**: Main server implementing the supervisor logic
- **`kallichore_api/`**: Auto-generated OpenAPI client/server code
- **`kcshared/`**: Shared types for Jupyter and WebSocket messages
- **`kcclient/`**: Command-line test client

### Message Flow
```
Frontend ↔ HTTP/WebSocket ↔ Kallichore ↔ ZeroMQ ↔ Jupyter Kernels
```

### Key Components

**Server (`kcserver/src/`)**:
- `main.rs`: Entry point and CLI argument parsing
- `session.rs`: Core session management and kernel lifecycle
- `websocket.rs`: WebSocket-to-ZeroMQ message proxy
- `auth.rs`: Authentication and HMAC message signing
- `kernel.rs`: Kernel process spawning and supervision

**API Layer (`kallichore_api/`)**:
- Generated from `kallichore.json` OpenAPI specification
- RESTful endpoints for session CRUD operations
- WebSocket upgrade handling
- Bearer token authentication middleware

**Shared Types (`kcshared/src/`)**:
- Jupyter protocol message structures
- WebSocket message wrappers
- Kernel handshake and discovery protocols

## Key Features

1. **Session Management**: Create, list, restart, and shutdown kernel sessions with per-session isolation
2. **Protocol Translation**: Seamless bridging between WebSocket and ZeroMQ protocols
3. **Kernel Supervision**: Process lifecycle management with heartbeat monitoring
4. **Security**: Bearer token authentication with HMAC-SHA256 message signing
5. **Multi-Platform**: Supports macOS, Windows, and Linux with automated releases

## API Development Notes

- The OpenAPI specification is in `kallichore.json`
- Generated code is in `kallichore_api/` with docs in `kallichore_api/docs/`
- Manual modifications to generated code must be wrapped in `--- Start/End Kallichore ---` comments
- Examples with TLS setup are in `kallichore_api/examples/`

## Dependencies

- ZeroMQ libraries (libsodium, pkg-config)
- OpenAPI Generator CLI for API regeneration
- Platform-specific build requirements for cross-compilation

## Logging

Use `RUST_LOG` environment variable for detailed debugging:
- `RUST_LOG=trace` for maximum verbosity
- `RUST_LOG=kallichore=debug` for library-specific logging

## Transport Types

Kallichore supports three different transport mechanisms for client connections:

### TCP (Default)
- **Platform**: All platforms (macOS, Windows, Linux)
- **Usage**: `--transport tcp` or omit (default)
- **Description**: Standard TCP sockets on 127.0.0.1
- **Best for**: General purpose, cross-platform compatibility

### Unix Domain Sockets
- **Platform**: Unix-like systems only (macOS, Linux)
- **Usage**: `--transport socket`
- **Description**: Unix domain sockets for inter-process communication with WebSocket protocol support
- **Protocol**: WebSocket over Unix domain sockets (supports `ws+unix:` URLs)
- **Best for**: High performance local communication, reduced overhead
- **Note**: Not supported on Windows

### Named Pipes
- **Platform**: Windows only
- **Usage**: `--transport named-pipe`
- **Description**: Windows named pipes for inter-process communication
- **Best for**: Windows-native IPC, integration with Windows applications
- **Note**: Not supported on Unix systems

Example usage:
```bash
# TCP (default)
./target/debug/kcserver --port 8080

# Unix domain socket with WebSocket protocol (macOS/Linux)
./target/debug/kcserver --transport socket

# Named pipe (Windows)
./target/debug/kcserver --transport named-pipe
```

### Connection Handshake (`--handshake-socket`)

kcserver reports its connection details over a **client-owned handshake socket**. This avoids
the file-scanning race some antivirus software introduces on Windows and keeps the bearer token
off disk.

- The client creates and listens on a same-user handshake endpoint (a Unix domain socket on
  Unix, a named pipe on Windows) *before* launching kcserver.
- kcserver is launched with `--handshake-socket <path>` plus `--transport <tcp|socket|named-pipe>`.
- After binding its main transport, kcserver connects to the handshake socket, writes a single
  JSON document (transport + address + `bearer_token` + `server_id` + pid + log path), and closes.
  See the `handshake_socket` module (`crates/kcserver/src/handshake_socket.rs`) for the payload.
- The handshake happens only at initial launch; reconnects use persisted state and perform no new
  handshake.
- The main transport is independent of the handshake socket, so `--handshake-socket` never
  influences transport selection. When `--handshake-socket` is omitted, kcserver logs its address
  and generated token to the console (convenient for manual/dev runs).

(Note: this is unrelated to the Jupyter *kernel* connection file in `connection_file.rs`, which
still exists.)

Example usage:
```bash
# Report over a handshake socket, TCP main transport
./target/debug/kcserver --handshake-socket /path/to/handshake.sock --transport tcp

# Handshake socket with a Unix-domain-socket main transport (macOS/Linux)
./target/debug/kcserver --handshake-socket /path/to/handshake.sock --transport socket

# Handshake named pipe with a named-pipe main transport (Windows)
./target/debug/kcserver.exe --handshake-socket \\.\pipe\kc-handshake --transport named-pipe
```

### WebSocket Protocol Support

**Unix Domain Sockets**: Starting with this version, Unix domain socket kernel client sessions use the WebSocket protocol instead of raw JSON. This enables clients to connect using `ws+unix:` URLs and provides a consistent WebSocket interface across all transport types.

**Client Connection Examples**:
- TCP WebSocket: `ws://localhost:8080/sessions/{session_id}/channels`
- Unix Socket WebSocket: `ws+unix:/path/to/socket:/sessions/{session_id}/channels` (conceptual - actual connection via domain socket path)

## MCP Server

`kcserver` hosts a Model Context Protocol server so external coding agents (Claude Code, Codex,
any MCP client) can reach the user's live sessions. It listens on its own loopback TCP socket,
separate from the main API transport, because agents need a URL.

- The listener starts when the first Positron workspace registers (`POST /mcp/workspaces`) and
  stops when the last one deregisters. No port is open unless someone asked for it.
- One supervisor can be shared by every window of a Positron server, so each registered workspace
  gets an endpoint of its own at `/mcp/w/<workspace_id>` with its own bearer token, distinct from
  the supervisor API token. Requests must present the token belonging to the endpoint they address,
  and must carry a loopback `Host` and `Origin`. A token presented at another workspace's endpoint
  is refused, so an agent holding a stale configuration fails loudly rather than driving the wrong
  sessions.
- A workspace ID is its display name slugified plus a short random suffix (`my-project-h7k2qa`), so
  the URL agents are configured with is readable. The suffix is not a secret — the token is — but
  it does keep two folders of the same name from sharing a record. An ID supplied at registration
  is honored only if it matches `[a-z0-9-]`, since it goes into the endpoint path.
- Every tool is scoped to the workspace whose endpoint it arrived on. A session belongs to the
  workspace that created it, named in `workspace_id` on `POST /sessions`, so ownership is settled
  without Positron being connected. A workspace also reaches sessions it reports holding over a
  frontend channel (`session_ids` in `hello`, then `sessions_changed`) as long as no other
  registered workspace owns them; that covers sessions that were already running when MCP was
  turned on. Naming another workspace's session returns `SESSION_NOT_VISIBLE`. Both the ownership
  and the claim outlive the window going away.
- Kernel tools (`list_sessions`, `get_session_history`, `execute_code`, `evaluate_code`,
  `interrupt_session`) are answered inside `kcserver` and keep working when Positron is disconnected.
- Every session keeps a bounded execution history (`execution_history.rs`), recorded in the ZeroMQ
  proxy so it covers code from any client: the last 100 non-silent executions, each with its input,
  output, and error clipped to a few kilobytes, a timestamp, and the `source`/`agent_name` from the
  request's `metadata.attribution` when present. The last few entries are in the session's `history`
  field and in `list_sessions`; all of them are at `GET /sessions/{id}/history` and
  `get_session_history`.
- Command tools (`get_positron_command_guide`, `list_positron_commands`, `run_positron_command`,
  `run_privileged_positron_command`, `get_plot`) are brokered to a window over `GET /mcp/workspaces/{id}/channel`, a WebSocket that works
  on all three transports. The command catalog and its guide (Positron's `positron-commands` skill,
  sent as markdown pages keyed by path) are cached, so reading and searching work while
  disconnected; running does not. Positron keeps the workspace ID in workspace-scoped state, so two
  windows onto one workspace share a record and attach a frontend channel each; commands go to
  whichever of them reported focus last, and move to a sibling if that window disappears
  mid-request.
- `run_positron_command` runs only commands Positron marks `read_only` in the catalog;
  `run_privileged_positron_command` runs the rest. Each request carries `privileged`, and the window
  refuses a command sent through the wrong tool, so the split holds against a stale catalog.
  `list_positron_commands` names each command's tool.
- Agent executions go through the same execution queue and WebSocket mirror as Positron's own, and
  are preceded by a `KernelMessage::ExecutionRequested` event naming the agent. That event buffers
  while no client is connected, so a window that reopens learns who ran the code it is seeing.
- Everything an agent runs is visible in the user's console. `evaluate_code` differs from
  `execute_code` only in `store_history`: it stays out of the session's history and leaves its
  execution counter alone. Neither uses the Jupyter `silent` flag, which would suppress both the
  result the agent asked for and the echo the user needs. Cancelling a call interrupts the kernel,
  and a call that carries a progress token gets its stream output as progress notifications.
- Agents that start their MCP servers as child processes run `kcserver mcp-stdio`, which relays
  JSON-RPC between stdio and a workspace's HTTP endpoint. It finds the endpoint from `--workspace`,
  then `POSITRON_MCP_URL`/`POSITRON_MCP_TOKEN`, then the workspace in Positron's connections
  directory (`--connections`) whose folder contains its working directory, preferring the most
  recently active on a tie. It ignores connection files whose `version` is not 1. It resolves lazily and
  again after a refusal, and answers the handshake, tool list, and tool calls itself while no
  endpoint answers, so an agent never has to reconnect. Stdout carries the protocol; logs go to
  stderr. A request is retried only when it never reached a handler. When a direct connection
  fails, it retries through the HTTP proxy in `http_proxy`/`all_proxy` (either case) if that proxy
  is on loopback, sending any credentials in its URL as `Proxy-Authorization`, which is how agents in a network sandbox reach the endpoint; a remote proxy is
  never used, since it would be handed the token.
- Connected agents are known through presence: for as long as it runs, the bridge holds
  `GET /mcp/w/<id>/presence` open, describing itself in the query string (`name`, `version`,
  `pid`, `cwd`). The workspace lists it while the response is open and drops it when the
  connection closes, however the bridge died. The list is in `serverStatus.mcp.workspaces[].clients`
  and is pushed to windows as `clients_changed` on the frontend channel, on attach and on every
  change. Deregistering a workspace ends its presence streams; bridges reopen them wherever the
  endpoint reappears. Direct HTTP clients have no presence and are not listed.

Code lives in `crates/kcserver/src/mcp/` (`listener.rs`, `handler.rs`, `workspaces.rs`, `auth.rs`,
`channel.rs`, `stdio_bridge.rs`), with shared frontend-channel message types in `crates/kcshared/src/mcp_frontend.rs`.
The protocol layer is the `rmcp` crate.

## Resource Monitoring

kcserver samples CPU, memory and thread counts for each kernel session and pushes them to
connected clients. Two options control it:

- `--resource-sample-interval <MS>`: how often to sample. `0` disables sampling entirely.
  Defaults to 1000 ms. Also adjustable at runtime through the server configuration API.
- `--resource-include-children <true|false>`: whether a session's child processes count
  towards its reported usage. Defaults to `true`. With `false`, only the kernel process
  itself is measured and no child enumeration happens at all. Also adjustable at runtime
  through the server configuration API.

The monitor never enumerates the system process table. Both the tree walk
(`process_tree.rs`) and the per-process sampling (`process_metrics.rs`) touch only the PIDs
belonging to a session:

- **Linux**: children come from `/proc/[pid]/task/[tid]/children`; metrics come from a single
  read of `/proc/[pid]/stat`.
- **macOS**: children come from `proc_listchildpids()`; metrics come from `proc_pid_rusage`
  (`ri_phys_footprint`, to match Activity Monitor) and `proc_pidinfo`. Note that libproc
  reports CPU times in Mach absolute time units, which are *not* nanoseconds on Apple
  silicon.
- **Windows**: each kernel is placed in its own job object nested inside the supervisor job
  (see `kernel_session/job_object.rs`), and job membership gives the process list without a
  snapshot. Metrics come from `GetProcessTimes` and `GetProcessMemoryInfo`.

Deliberately **not** used: `sysinfo`'s `refresh_processes_specifics`. Despite taking a PID
filter, it enumerates every process on the system first and filters afterwards, on all three
platforms.

## Testing

### Running Tests

```bash
# Run all tests
cargo test

# Run with verbose output
cargo test -- --nocapture
```

### Test Types

- **Unit tests**: Located within `src/` files using `#[cfg(test)]` modules
- **Integration tests**: Located in `crates/kcserver/tests/`
  - `integration_test.rs`: General TCP and WebSocket functionality
  - `named_pipe_test.rs`: Windows named pipe specific tests (Windows only)
  - `mcp_tests.rs`: MCP registration, auth, and command brokering over the real HTTP stack
  - `mcp_execute_tests.rs`: MCP kernel tools against a real ipykernel
  - `mcp_stdio_tests.rs`: the `kcserver mcp-stdio` bridge, driven over stdio against a real server
- **Platform-specific tests**: Automatically disabled on unsupported platforms

### Test Environment

Tests automatically:
- Start temporary server instances
- Create isolated temporary directories
- Handle platform-specific transport mechanisms
- Clean up resources after completion

## Suspend

With `--suspend-dir <path>`, sessions whose kernels advertise `"suspend"` in
`supported_features` can be suspended to disk and resumed later, possibly by another
server sharing the directory. Without it every suspend endpoint returns `suspend_disabled`.

- The kernel protocol is `doc/suspend-protocol.md`; the on-disk store is `doc/suspend-store.md`.
- Code is in `crates/kcserver/src/suspend/`: `store.rs` (records, locks, quota, crash
  recovery), `session.rs` (suspending one session), `restore.rs` (resume and restore),
  `policy.rs` (suspend-all, strict and best effort; shutdown and cancel on attach). Control requests and their IOPub
  replies go through `kernel_session/control.rs`.
- IOPub `status` parented to a control request never changes session status, and while a
  session is `suspending` websocket executions are held and answered with
  `SessionSuspended` if the suspend succeeds.
- Kernels are started with SIGTERM ignored when suspend is enabled, so a signal sent to
  every process (as Kubernetes does) reaches only the supervisor.
- `--shutdown-action suspend` (or `shutdown_action` in the server configuration) makes every
  shutdown (idle timer, `POST /shutdown`, SIGINT/SIGTERM, and the no-client grace) suspend what it
  can before exiting. Child processes do not block a best-effort suspend that ends in an exit, since
  the exit stops them anyway; those sessions wait until the exit can no longer be cancelled. Until then the shutdown also waits for
  busy sessions, except ones that are offline or waiting for input, and a client attaching to a session
  that is running or yet to start, or starting, adopting, resuming or restarting one, cancels it. A client attaching to a session being suspended automatically cancels the
  operation and the exit, except after a signal.
- Tests: `tests/suspend_test.rs`, against `tests/suspend_test_kernel.py`.
