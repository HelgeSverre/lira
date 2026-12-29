//! Dedicated VM Thread
//!
//! Spawns a dedicated std::thread per WebSocket session that owns the non-Send VM.
//! Communication happens via tokio::sync::mpsc channels, allowing the async WebSocket
//! handler to interact with the synchronous VM execution.

use std::panic::AssertUnwindSafe;
use std::thread::{self, JoinHandle};
use std::time::Duration;

use liravm::{DebugSession, SandboxPolicy};
use tokio::sync::{mpsc, oneshot};

use crate::protocol::{ClientMessage, ServerMessage};
use crate::session_handlers::handle_client_message;
use crate::ui_session::UiSession;

/// Channel buffer size for commands
const CHANNEL_BUFFER_SIZE: usize = 32;

/// Default timeout for command responses (30 seconds)
const DEFAULT_TIMEOUT_SECS: u64 = 30;

/// Default timeout for waiting on VM thread join during shutdown (5 seconds)
const SHUTDOWN_JOIN_TIMEOUT_SECS: u64 = 5;

/// Commands sent from WebSocket handler to VM thread
pub enum VmCommand {
    /// Execute a client message and get response
    Execute {
        message: ClientMessage,
        response_tx: oneshot::Sender<VmResponse>,
    },
    /// Shutdown the VM thread
    Shutdown,
}

/// Response from VM thread
pub struct VmResponse {
    /// Server messages to send back to client
    pub messages: Vec<ServerMessage>,
    /// Whether the WebSocket connection should terminate
    pub terminate: bool,
}

/// Errors that can occur when communicating with VM thread
#[derive(Debug)]
pub enum VmError {
    /// VM thread died unexpectedly
    ThreadDied,
    /// Command timed out
    Timeout,
    /// Response channel was closed
    ResponseChannelClosed,
    /// Channel is full (backpressure)
    #[allow(dead_code)]
    ChannelFull,
}

impl std::fmt::Display for VmError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            VmError::ThreadDied => write!(f, "VM thread died unexpectedly"),
            VmError::Timeout => write!(f, "VM command timed out"),
            VmError::ResponseChannelClosed => write!(f, "Response channel closed"),
            VmError::ChannelFull => write!(f, "Command channel full"),
        }
    }
}

impl std::error::Error for VmError {}

/// Handle to communicate with the VM thread
pub struct VmThreadHandle {
    /// Channel to send commands to the VM thread
    command_tx: mpsc::Sender<VmCommand>,
    /// Thread join handle (used for cleanup)
    join_handle: Option<JoinHandle<()>>,
}

impl VmThreadHandle {
    /// Spawn a new VM thread and return a handle to communicate with it
    pub fn spawn() -> Self {
        let (command_tx, command_rx) = mpsc::channel(CHANNEL_BUFFER_SIZE);

        let join_handle = thread::spawn(move || {
            vm_thread_main(command_rx);
        });

        Self {
            command_tx,
            join_handle: Some(join_handle),
        }
    }

    /// Send a command to the VM thread and wait for response
    pub async fn send_command(&self, message: ClientMessage) -> Result<VmResponse, VmError> {
        let (response_tx, response_rx) = oneshot::channel();

        // Send command to VM thread
        self.command_tx
            .send(VmCommand::Execute {
                message,
                response_tx,
            })
            .await
            .map_err(|_| VmError::ThreadDied)?;

        // Wait for response with timeout
        match tokio::time::timeout(Duration::from_secs(DEFAULT_TIMEOUT_SECS), response_rx).await {
            Ok(Ok(response)) => Ok(response),
            Ok(Err(_)) => Err(VmError::ResponseChannelClosed),
            Err(_) => Err(VmError::Timeout),
        }
    }

    /// Shutdown the VM thread gracefully without blocking the Tokio worker thread.
    pub async fn shutdown(&mut self) {
        self.shutdown_with_timeout(Duration::from_secs(SHUTDOWN_JOIN_TIMEOUT_SECS))
            .await;
    }

    /// Shutdown the VM thread with a bounded timeout so a wedged VM thread
    /// cannot hang shutdown forever.
    async fn shutdown_with_timeout(&mut self, timeout: Duration) {
        // Send shutdown command (bounded so a full channel cannot hang shutdown)
        let _ = tokio::time::timeout(timeout, self.command_tx.send(VmCommand::Shutdown)).await;

        // Wait for thread to finish on a blocking pool thread, bounded by timeout
        if let Some(handle) = self.join_handle.take() {
            let join_task = tokio::task::spawn_blocking(move || handle.join());
            match tokio::time::timeout(timeout, join_task).await {
                Ok(Ok(_)) => {}
                Ok(Err(e)) => tracing::warn!("VM thread join task failed: {}", e),
                Err(_) => tracing::warn!("Timed out waiting for VM thread to shut down"),
            }
        }
    }
}

impl Drop for VmThreadHandle {
    fn drop(&mut self) {
        // Best-effort shutdown - use try_send since we can't await in Drop
        let _ = self.command_tx.try_send(VmCommand::Shutdown);

        // Don't block in Drop, let the thread finish on its own
        // The thread will exit when it receives Shutdown or when the channel is dropped
    }
}

/// Create a sandboxed `DebugSession` for playground WebSocket execution.
fn new_sandboxed_session() -> DebugSession {
    let session = DebugSession::new();
    session.set_sandbox_policy(SandboxPolicy::sandboxed());
    session
}

/// Main loop for the VM thread
fn vm_thread_main(mut command_rx: mpsc::Receiver<VmCommand>) {
    // Create a single-threaded tokio runtime for channel operations
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("Failed to create tokio runtime in VM thread");

    // Create the debug session and optional live UI session (both own non-Send VMs)
    let mut session = new_sandboxed_session();
    let mut ui_session: Option<UiSession> = None;

    rt.block_on(async {
        // Process commands until shutdown or channel close
        while let Some(command) = command_rx.recv().await {
            match command {
                VmCommand::Execute {
                    message,
                    response_tx,
                } => {
                    // Handle the message with panic recovery
                    let response = match std::panic::catch_unwind(AssertUnwindSafe(|| {
                        handle_client_message(&mut session, &mut ui_session, message)
                    })) {
                        Ok(response) => response,
                        Err(panic_info) => {
                            // Extract panic message
                            let panic_msg = if let Some(s) = panic_info.downcast_ref::<&str>() {
                                s.to_string()
                            } else if let Some(s) = panic_info.downcast_ref::<String>() {
                                s.clone()
                            } else {
                                "Unknown panic".to_string()
                            };

                            tracing::error!("VM panic: {}", panic_msg);

                            // Reset sessions after panic
                            session = new_sandboxed_session();
                            ui_session = None;

                            VmResponse {
                                messages: vec![ServerMessage::RuntimeError {
                                    message: format!("Internal VM error: {}", panic_msg),
                                    location: None,
                                }],
                                terminate: false,
                            }
                        }
                    };

                    // Send response (ignore error if receiver dropped)
                    let _ = response_tx.send(response);
                }
                VmCommand::Shutdown => {
                    // Shutdown requested
                    break;
                }
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn shutdown_completes_gracefully_without_blocking_runtime() {
        let mut handle = VmThreadHandle::spawn();
        let resp = handle
            .send_command(ClientMessage::Ping)
            .await
            .expect("ping succeeds");
        assert!(matches!(resp.messages.as_slice(), [ServerMessage::Pong]));

        handle.shutdown().await;
        assert!(handle.join_handle.is_none());
    }

    #[tokio::test]
    async fn shutdown_times_out_cleanly_if_thread_is_wedged() {
        let (command_tx, _command_rx) = mpsc::channel(1);
        let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
        let join_handle = thread::spawn(move || {
            let _ = release_rx.recv();
        });

        let mut handle = VmThreadHandle {
            command_tx,
            join_handle: Some(join_handle),
        };

        let start = std::time::Instant::now();
        handle
            .shutdown_with_timeout(Duration::from_millis(50))
            .await;
        assert!(
            start.elapsed() < Duration::from_secs(2),
            "shutdown must not hang forever on a wedged thread"
        );
        assert!(handle.join_handle.is_none());

        // Let the dummy thread exit cleanly so it isn't leaked.
        let _ = release_tx.send(());
    }

    #[tokio::test]
    async fn vm_thread_session_enforces_sandbox() {
        let mut handle = VmThreadHandle::spawn();
        let resp = handle
            .send_command(ClientMessage::Run {
                source: "println(file_exists(\"/tmp\"))".to_string(),
                fiber_mode: false,
            })
            .await
            .expect("run completes with sandbox error");
        assert!(
            resp.messages.iter().any(|m| matches!(
                m,
                ServerMessage::RuntimeError { message, .. }
                    if message.contains("sandbox") && message.contains("filesystem")
            )),
            "expected sandbox RuntimeError, got: {:?}",
            resp.messages
        );

        handle.shutdown().await;
    }

    #[tokio::test]
    async fn vm_thread_runs_live_liui_session_and_handles_stop_gracefully() {
        let mut handle = VmThreadHandle::spawn();
        let source = r#"
script {
    @reactive
    class State { pub var n: int }
    let state = State { n: 0 }
}
Window {
    title: "Thread Test"
    VBox {
        Label { id: "lbl", text: ${"N=" + state.n} }
        Button { id: "btn", text: "+", onClick: || state.n += 1 }
    }
}
"#;
        let run_resp = handle
            .send_command(ClientMessage::RunUi {
                source: source.to_string(),
            })
            .await
            .expect("runUi completes");

        let btn_id = run_resp
            .messages
            .iter()
            .find_map(|m| match m {
                ServerMessage::UiTree { snapshot } => snapshot
                    .widgets
                    .values()
                    .find(|w| w.str_props.get("id").is_some_and(|v| v == "btn"))
                    .map(|w| w.id),
                _ => None,
            })
            .expect("UiTree with btn widget");

        let click_resp = handle
            .send_command(ClientMessage::UiEvent {
                widget_id: btn_id,
                event: "click".to_string(),
                payload: None,
            })
            .await
            .expect("uiEvent completes");

        let label_text = click_resp.messages.iter().find_map(|m| match m {
            ServerMessage::UiTree { snapshot } => snapshot
                .widgets
                .values()
                .find(|w| w.str_props.get("id").is_some_and(|v| v == "lbl"))
                .and_then(|w| w.str_props.get("text"))
                .cloned(),
            _ => None,
        });
        assert_eq!(label_text.as_deref(), Some("N=1"));

        let stop_resp = handle
            .send_command(ClientMessage::StopUi)
            .await
            .expect("stopUi completes");
        assert!(matches!(
            stop_resp.messages.as_slice(),
            [ServerMessage::UiClosed]
        ));

        let after_stop = handle
            .send_command(ClientMessage::UiEvent {
                widget_id: btn_id,
                event: "click".to_string(),
                payload: None,
            })
            .await
            .expect("uiEvent after stopUi returns error gracefully");
        assert!(matches!(
            after_stop.messages.as_slice(),
            [ServerMessage::RuntimeError { message, .. }] if message.contains("No active UI session")
        ));

        handle.shutdown().await;
    }
}
