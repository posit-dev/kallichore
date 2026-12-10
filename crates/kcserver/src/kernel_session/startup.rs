//
// startup.rs
//
// Copyright (C) 2024-2025 Posit Software, PBC. All rights reserved.
// Licensed under the Elastic License 2.0. See LICENSE.txt for license information.
//
//

//! Kernel startup logic and coordination.

use kallichore_api::models::{self, StartupError};
use kcshared::kernel_info::KernelInfoReply;
use std::collections::HashMap;
use std::sync::{Arc, Weak};
use std::{fs, process::Stdio};
use tokio::sync::RwLock;

use crate::mcp::listener::session_endpoint_url;
use crate::mcp::{McpState, MCP_TOKEN_VAR, MCP_URL_VAR};
use crate::{
    connection_file::ConnectionFile, error::KSError, kernel_state::KernelState,
    startup_status::StartupStatus,
};

use super::environment::EnvironmentResolver;
use super::process::ProcessMonitor;
use super::shell_wrapper::ShellCommandBuilder;
use super::utils::strip_startup_markers;

/// Coordinates the kernel startup process.
pub struct StartupCoordinator {
    /// Session ID for logging
    pub session_id: String,

    /// Session model
    pub model: models::NewSession,

    /// Shared kernel state
    pub state: Arc<RwLock<KernelState>>,

    /// The MCP server, for the endpoint this session's kernel is given. Weak
    /// because the MCP server holds the sessions.
    pub mcp: Weak<McpState>,

    /// Kernel command line arguments
    pub argv: Vec<String>,

    /// Interrupt event handle (Windows only)
    #[cfg(windows)]
    pub interrupt_event_handle: Option<isize>,

    /// The shell used for startup (for error reporting)
    pub shell_used: Option<String>,

    /// The startup command/script executed (for error reporting)
    pub startup_command: Option<String>,
}

impl StartupCoordinator {
    /// Validate that the session can be started.
    pub fn validate_startup(&self) -> Result<(), StartupError> {
        // Ensure that we have some arguments
        if self.argv.is_empty() {
            let err = KSError::ProcessStartFailed(anyhow::anyhow!("No arguments provided"));
            return Err(StartupError {
                exit_code: None,
                output: None,
                error: err.to_json(None),
            });
        }

        // Validate startup_environment_arg usage. Treat an empty string the
        // same as None, so it doesn't generate a spurious warning.
        if self
            .model
            .startup_environment_arg
            .as_deref()
            .is_some_and(|arg| !arg.is_empty())
        {
            match self.model.startup_environment {
                models::StartupEnvironment::Command | models::StartupEnvironment::Script => {
                    // Valid - these modes require an arg
                }
                _ => {
                    log::warn!(
                        "[session {}] startup_environment_arg specified but startup_environment is {:?} (ignored)",
                        self.session_id,
                        self.model.startup_environment
                    );
                }
            }
        }

        Ok(())
    }

    /// Substitute the connection file path in argv.
    pub fn substitute_connection_file(
        &self,
        argv: &[String],
        connection_file_path: &std::path::Path,
    ) -> Vec<String> {
        argv.iter()
            .map(|arg| {
                if arg.contains("{connection_file}") {
                    arg.replace("{connection_file}", connection_file_path.to_str().unwrap())
                } else {
                    arg.clone()
                }
            })
            .collect()
    }

    /// Resolve the environment variables for the kernel process.
    pub async fn resolve_environment(&self) -> Result<HashMap<String, String>, StartupError> {
        // Read the set of environment variable actions from the state
        let env_var_actions = {
            let state = self.state.read().await;
            state.env_vars.clone()
        };

        // Create the environment resolver
        #[cfg(windows)]
        let resolver = {
            use super::environment::get_parent_process_handle;

            EnvironmentResolver::new(env_var_actions)
                .with_interrupt_handle(self.interrupt_event_handle)
                .with_parent_handle(get_parent_process_handle())
        };

        #[cfg(not(windows))]
        let resolver = EnvironmentResolver::new(env_var_actions);

        // Resolve the environment
        let mut resolved_env = resolver.resolve();
        self.apply_mcp_environment(&mut resolved_env).await;

        // Store the resolved environment back in the kernel state
        {
            let mut state = self.state.write().await;
            state.resolved_env = resolved_env.clone();
        }

        Ok(resolved_env)
    }

    /// Give the kernel the MCP endpoint of the workspace that owns it, or take
    /// away any it would otherwise have inherited.
    ///
    /// An MCP client is as likely to be a library the user loads in their
    /// console -- `ellmer`, `chatlas` -- as an agent in a terminal, and such a
    /// client has no other way to find the workspace it is sitting in. What it
    /// gets is the same endpoint and the same token as any other agent, so it
    /// can drive the IDE exactly as one can, plus the name of its own session
    /// so the server knows not to run code back into it.
    ///
    /// The variables are cleared first because Positron publishes them into the
    /// environment of the extension host, which is what starts the supervisor,
    /// so they can arrive here by inheritance. An inherited pair names whichever
    /// workspace's window happened to start the supervisor, which is not
    /// necessarily the one this session belongs to; a session with no owner at
    /// all must not be handed a credential by accident. The supervisor holds the
    /// live token and knows who owns the session, so it is the only honest
    /// source, and it overrides.
    ///
    /// Resolved at every launch rather than at session creation, so a restarted
    /// kernel picks up a token issued since, and a session that predates the
    /// workspace's registration gets one on its next restart.
    async fn apply_mcp_environment(&self, env: &mut HashMap<String, String>) {
        env.remove(MCP_URL_VAR);
        env.remove(MCP_TOKEN_VAR);

        let Some(workspace_id) = self.model.workspace_id.as_deref() else {
            return;
        };
        let Some(mcp) = self.mcp.upgrade() else {
            return;
        };
        let (Some(port), Some(token)) = (mcp.port().await, mcp.registry.token(workspace_id).await)
        else {
            log::info!(
                "[session {}] MCP workspace '{}' is no longer serving; the kernel gets no endpoint",
                self.session_id,
                workspace_id
            );
            return;
        };

        let url = session_endpoint_url(port, workspace_id, &self.session_id);
        log::info!(
            "[session {}] Kernel can reach its workspace's MCP endpoint at {}",
            self.session_id,
            url
        );
        env.insert(MCP_URL_VAR.to_string(), url);
        env.insert(MCP_TOKEN_VAR.to_string(), token);
    }

    /// Build the command to start the kernel.
    pub async fn build_command(
        &mut self,
        argv: &[String],
        resolved_env: &HashMap<String, String>,
        working_directory: &str,
    ) -> Result<tokio::process::Command, StartupError> {
        // Create the shell command builder
        #[cfg(not(target_os = "windows"))]
        let shell_builder = ShellCommandBuilder::new(
            self.session_id.clone(),
            self.model.startup_environment.clone(),
            self.model.startup_environment_arg.clone(),
            working_directory.to_string(),
        );
        #[cfg(target_os = "windows")]
        let shell_builder = ShellCommandBuilder::new(
            self.session_id.clone(),
            self.model.startup_environment.clone(),
        );

        // Try to build a shell-wrapped command
        let shell_command_info = shell_builder.build_command(argv, resolved_env)?;

        // If we formed a shell command, use it; otherwise, use the original args
        let mut cmd = match shell_command_info {
            Some(info) => {
                // Store shell and startup command information for error reporting
                self.shell_used = info.shell_used;
                self.startup_command = info.startup_arg;
                info.command
            }
            None => {
                let mut cmd = tokio::process::Command::new(&argv[0]);
                cmd.args(&argv[1..]);
                cmd
            }
        };

        // Set the working directory if specified and valid
        if !working_directory.is_empty() {
            match fs::metadata(working_directory) {
                Ok(metadata) => {
                    if metadata.is_dir() {
                        #[cfg(target_os = "windows")]
                        let Some(working_directory) = spawnable_working_dir(working_directory) else {
                            log::warn!(
                                "[session {}] Requested working directory '{}' is too long to start a process in and has no short name; using current directory",
                                self.session_id,
                                working_directory
                            );
                            return Ok(cmd);
                        };
                        cmd.current_dir(&working_directory);
                        log::trace!(
                            "[session {}] Set working directory to '{}'",
                            self.session_id,
                            working_directory
                        );
                    } else {
                        log::warn!(
                            "[session {}] Requested working directory '{}' exists but is not a directory; using current directory '{}'",
                            self.session_id,
                            working_directory,
                            match std::env::current_dir() {
                                Ok(dir) => dir.display().to_string(),
                                Err(e) => format!("<error: {}>", e),
                            }
                        );
                    }
                }
                Err(e) => {
                    log::warn!(
                        "[session {}] Requested working directory '{}' could not be read ({}); using current directory '{}'",
                        self.session_id,
                        working_directory,
                        e,
                        match std::env::current_dir() {
                            Ok(dir) => dir.display().to_string(),
                            Err(e) => format!("<error: {}>", e),
                        }
                    );
                }
            }
        }

        Ok(cmd)
    }

    /// Spawn the kernel process and set up output capture.
    pub async fn spawn_kernel_process(
        &self,
        cmd: &mut tokio::process::Command,
        resolved_env: &HashMap<String, String>,
        process_monitor: &ProcessMonitor,
    ) -> Result<tokio::process::Child, StartupError> {
        // On Windows, give the kernel its own (hidden) console rather than
        // letting it inherit the supervisor's console handle.
        //
        // The supervisor is often launched inside a terminal whose
        // pseudoconsole (conpty) is destroyed when the launching client (e.g.
        // Positron) exits. If the supervisor is left running as an orphan
        // (e.g. it survives the client's exit), it is then holding a dangling
        // console. A kernel spawned afterwards would inherit that dead console
        // and fail during process/DLL initialization with
        // STATUS_DLL_INIT_FAILED (exit code 0xC0000142), before producing any
        // output. CREATE_NO_WINDOW runs the kernel as a console application
        // with its own console and no window, isolating it from the
        // supervisor's console lifetime so kernels can still be started after
        // a client disconnects and reconnects.
        #[cfg(target_os = "windows")]
        {
            // CREATE_NO_WINDOW; see
            // https://learn.microsoft.com/windows/win32/procthread/process-creation-flags
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            cmd.creation_flags(CREATE_NO_WINDOW);
        }

        // Kernels that can be suspended ignore SIGTERM, so that a signal sent
        // to every process (as on Kubernetes) reaches only the supervisor,
        // which then decides their fate. SIG_IGN survives exec.
        #[cfg(unix)]
        if crate::suspend::store().is_some() {
            // SAFETY: signal() is async-signal-safe.
            #[allow(unsafe_code)]
            unsafe {
                cmd.pre_exec(|| {
                    libc::signal(libc::SIGTERM, libc::SIG_IGN);
                    Ok(())
                });
            }
        }

        // Spawn the process
        let mut child = match cmd
            .env_remove(MCP_URL_VAR)
            .env_remove(MCP_TOKEN_VAR)
            .envs(resolved_env)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
        {
            Ok(child) => child,
            Err(e) => {
                log::error!("Failed to start kernel: {}", e);
                {
                    // Mark kernel as exited since it never started
                    let mut state = self.state.write().await;
                    state
                        .set_status(
                            models::Status::Exited,
                            Some(format!("failed to spawn process: {}", e)),
                        )
                        .await;
                }
                let err = KSError::ProcessStartFailed(anyhow::anyhow!("{}", e));
                return Err(StartupError {
                    exit_code: e.raw_os_error(),
                    output: None,
                    error: err.to_json(None),
                });
            }
        };

        // Place the kernel in the supervisor's kill-on-close job object so it is
        // terminated if the supervisor exits. On Windows, spawning with
        // CREATE_NO_WINDOW (above) gives the kernel its own console and so
        // detaches it from the supervisor's console lifetime; without the job
        // object the kernel would be left orphaned when the supervisor exits.
        super::job_object::assign_to_jobs(&self.session_id, &child);

        // Capture output streams
        process_monitor.capture_output_streams(&mut child);

        // Get the process ID
        let pid = child.id();
        {
            let mut state = self.state.write().await;
            state.process_id = pid;
            log::trace!(
                "[session {}]: Session child process started with pid {}",
                self.session_id,
                match pid {
                    Some(pid) => pid.to_string(),
                    None => "<none>".to_string(),
                }
            );
        }

        Ok(child)
    }

    /// Handle kernel info after successful connection.
    pub async fn handle_kernel_info(&self, kernel_info: &serde_json::Value) {
        // Save the kernel info to the state first
        {
            let mut state = self.state.write().await;
            state.set_kernel_info(kernel_info.clone());

            // A successful kernel_info_reply means the kernel is alive and has
            // finished handling a shell request, i.e. it's idle and ready to
            // execute. Promote the status to Idle now rather than waiting for
            // the kernel's startup `status: idle` message on iopub, which can
            // be missed if the iopub SUB socket subscribes after the kernel
            // emits it (a slow-joiner race that otherwise leaves the session
            // stuck in 'starting'). Only promote from a startup state so we
            // don't clobber a status the iopub stream may have already set.
            if matches!(
                state.status,
                models::Status::Uninitialized | models::Status::Starting | models::Status::Ready
            ) {
                state
                    .set_status(
                        models::Status::Idle,
                        Some(String::from("kernel_info_reply received")),
                    )
                    .await;
            }
        }

        // Try to parse the kernel info to extract prompts
        let parsed = serde_json::from_value::<KernelInfoReply>(kernel_info.clone());
        match parsed {
            Ok(info) => {
                if let Some(language_info) = info.language_info.positron {
                    // Write the input and continuation prompts to the kernel state
                    let mut state = self.state.write().await;
                    if let Some(input_prompt) = &language_info.input_prompt {
                        log::trace!(
                            "[session {}] Got input prompt from kernel info: {}",
                            self.session_id,
                            input_prompt
                        );
                        state.input_prompt = input_prompt.clone();
                    }
                    if let Some(continuation_prompt) = &language_info.continuation_prompt {
                        log::trace!(
                            "[session {}] Got continuation prompt from kernel info: {}",
                            self.session_id,
                            continuation_prompt
                        );
                        state.continuation_prompt = continuation_prompt.clone();
                    }
                }
            }
            Err(e) => {
                log::warn!(
                    "[session {}] Failed to parse kernel info: {} (content: {}); passing to client anyway",
                    self.session_id,
                    e,
                    serde_json::to_string(kernel_info).unwrap_or_else(|_| "<could not serialize>".to_string())
                );
            }
        }
    }

    /// Process startup results and return appropriate response.
    pub fn process_startup_result(
        &self,
        startup_result: Result<StartupStatus, async_channel::RecvError>,
    ) -> Result<serde_json::Value, StartupError> {
        match startup_result {
            Ok(StartupStatus::Connected(kernel_info)) => {
                log::trace!(
                    "[session {}] Kernel sockets connected successfully, returning from start",
                    self.session_id
                );
                Ok(kernel_info)
            }
            Ok(StartupStatus::ConnectionFailed(output, err)) => {
                // Determine what failed by analyzing the output markers
                let error_context = self.determine_connection_failure_context(&output);

                // Strip markers from output before showing to user
                let clean_output = strip_startup_markers(&output);

                log::error!("[session {}] {}: {}", self.session_id, error_context, err);
                log::error!(
                    "[session {}] Output before failure: \n{}",
                    self.session_id,
                    clean_output
                );

                Err(StartupError {
                    exit_code: Some(130),
                    output: Some(clean_output),
                    error: err.to_json(Some(error_context)),
                })
            }
            Ok(StartupStatus::AbnormalExit(exit_code, output, err)) => {
                // Determine what failed by analyzing the output markers
                let error_context = self.determine_abnormal_exit_context(&output);

                // Strip markers from output before showing to user
                let clean_output = strip_startup_markers(&output);

                log::error!(
                    "[session {}] {}: exit code {}: {}",
                    self.session_id,
                    error_context,
                    exit_code,
                    err
                );
                log::error!(
                    "[session {}] Output before exit: \n{}",
                    self.session_id,
                    clean_output
                );

                Err(StartupError {
                    exit_code: Some(exit_code),
                    output: Some(clean_output),
                    error: err.to_json(Some(error_context)),
                })
            }
            Err(e) => {
                let err = KSError::StartFailed(anyhow::anyhow!("{}", e));
                err.log();
                Err(StartupError {
                    exit_code: None,
                    output: None,
                    error: err.to_json(None),
                })
            }
        }
    }

    /// Determine the context for a connection failure based on output.
    fn determine_connection_failure_context(&self, output: &str) -> String {
        // Build shell context prefix if available
        let shell_context = self
            .shell_used
            .as_ref()
            .map(|s| format!("Shell: {}\n", s))
            .unwrap_or_default();

        match self.model.startup_environment {
            models::StartupEnvironment::Command => {
                let cmd_context = self
                    .startup_command
                    .as_ref()
                    .map(|c| format!("Startup command: {}\n", c))
                    .unwrap_or_default();

                if output.contains("KALLICHORE_STARTUP_BEGIN") {
                    if output.contains("KALLICHORE_STARTUP_SUCCESS") {
                        format!(
                            "{}{}Kernel failed to connect to ZeroMQ sockets",
                            shell_context, cmd_context
                        )
                    } else {
                        format!(
                            "{}{}Startup command failed to execute",
                            shell_context, cmd_context
                        )
                    }
                } else {
                    format!(
                        "{}{}Startup command failed before execution",
                        shell_context, cmd_context
                    )
                }
            }
            models::StartupEnvironment::Script => {
                let script_context = self
                    .startup_command
                    .as_ref()
                    .map(|c| format!("Startup script: {}\n", c))
                    .unwrap_or_default();

                if output.contains("KALLICHORE_STARTUP_BEGIN") {
                    if output.contains("KALLICHORE_STARTUP_SUCCESS") {
                        format!(
                            "{}{}Kernel failed to connect to ZeroMQ sockets",
                            shell_context, script_context
                        )
                    } else {
                        format!(
                            "{}{}Startup script failed to execute",
                            shell_context, script_context
                        )
                    }
                } else {
                    format!(
                        "{}{}Startup script failed before execution",
                        shell_context, script_context
                    )
                }
            }
            _ => String::from("Kernel failed to connect to ZeroMQ sockets"),
        }
    }

    /// Determine the context for an abnormal exit based on output.
    fn determine_abnormal_exit_context(&self, output: &str) -> String {
        // Build shell context prefix if available
        let shell_context = self
            .shell_used
            .as_ref()
            .map(|s| format!("Shell: {}\n", s))
            .unwrap_or_default();

        match self.model.startup_environment {
            models::StartupEnvironment::Command => {
                let cmd_context = self
                    .startup_command
                    .as_ref()
                    .map(|c| format!("Startup command: {}\n", c))
                    .unwrap_or_default();

                if output.contains("KALLICHORE_STARTUP_BEGIN") {
                    if output.contains("KALLICHORE_STARTUP_SUCCESS") {
                        format!("{}{}Kernel failed to start", shell_context, cmd_context)
                    } else {
                        format!("{}{}Startup command failed", shell_context, cmd_context)
                    }
                } else {
                    format!(
                        "{}{}Startup command could not be executed",
                        shell_context, cmd_context
                    )
                }
            }
            models::StartupEnvironment::Script => {
                let script_context = self
                    .startup_command
                    .as_ref()
                    .map(|c| format!("Startup script: {}\n", c))
                    .unwrap_or_default();

                if output.contains("KALLICHORE_STARTUP_BEGIN") {
                    if output.contains("KALLICHORE_STARTUP_SUCCESS") {
                        format!("{}{}Kernel failed to start", shell_context, script_context)
                    } else {
                        format!("{}{}Startup script failed", shell_context, script_context)
                    }
                } else {
                    format!(
                        "{}{}Startup script could not be executed",
                        shell_context, script_context
                    )
                }
            }
            _ => String::from("Kernel failed to start"),
        }
    }

    /// Write a connection file to disk.
    pub fn write_connection_file(
        &self,
        connection_file: &ConnectionFile,
        file_type: &str,
    ) -> Result<std::path::PathBuf, StartupError> {
        let mut file_name = std::ffi::OsString::from(format!("{}_", file_type));
        file_name.push(&self.session_id);
        file_name.push(".json");
        let file_path = std::env::temp_dir().join(file_name);

        connection_file
            .to_file(file_path.clone())
            .map_err(|e| StartupError {
                exit_code: None,
                output: None,
                error: KSError::ProcessStartFailed(anyhow::anyhow!(
                    "Failed to write {} file: {}",
                    file_type,
                    e
                ))
                .to_json(None),
            })?;

        log::debug!(
            "Wrote {} file for session {} at {:?}",
            file_type,
            self.session_id,
            file_path
        );

        Ok(file_path)
    }
}

/// Returns a form of `dir` that `CreateProcess` accepts as a working
/// directory. Unlike other paths, a process's working directory is limited to
/// MAX_PATH even when long paths are enabled, so longer directories are
/// replaced by their 8.3 short name, when the volume has one.
#[cfg(target_os = "windows")]
#[allow(unsafe_code)]
fn spawnable_working_dir(dir: &str) -> Option<String> {
    use windows::core::HSTRING;
    use windows::Win32::Storage::FileSystem::GetShortPathNameW;

    // MAX_PATH less the trailing backslash and the null terminator
    const MAX_DIR_LEN: usize = 258;
    let fits = |d: &str| d.encode_utf16().count() <= MAX_DIR_LEN;
    if fits(dir) {
        return Some(dir.to_string());
    }

    // The verbatim (`\\?\`) form lets us name a path longer than MAX_PATH
    let long = HSTRING::from(fs::canonicalize(dir).ok()?.as_os_str());
    let mut buf = vec![0u16; 32768];
    // SAFETY: `long` is null-terminated and `buf` is a valid output buffer.
    let len = unsafe { GetShortPathNameW(&long, Some(&mut buf)) } as usize;
    if len == 0 || len > buf.len() {
        return None;
    }
    let short = String::from_utf16(&buf[..len]).ok()?;
    let short = match short.strip_prefix(r"\\?\UNC\") {
        Some(rest) => format!(r"\\{}", rest),
        None => short.strip_prefix(r"\\?\").unwrap_or(&short).to_string(),
    };
    fits(&short).then_some(short)
}
