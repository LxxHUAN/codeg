//! `codeg-mcp` — the per-launch stdio MCP companion that an agent CLI runs
//! to surface codeg's tools to its LLM: the multi-agent delegation tools
//! (`delegate_to_agent` etc.), `check_user_feedback` (pull the user's mid-turn
//! steering notes), `ask_user_question` (block on a multiple-choice card), and
//! `get_session_info` (resolve a referenced session by id), plus the
//! chat-authoring tools (`create_automation` / `create_work_task`) and the
//! `submit_result` of a `codeg-cli --output-schema` run, gated by the
//! `--features` groups (`delegation` / `feedback` / `ask` / `sessions` /
//! `tasks` / `result` / `automations` / `taskboard`).
//!
//! The agent's MCP config (injected by codeg via `load_mcp_servers_for_agent`)
//! spawns this binary with three required flags:
//!
//!   codeg-mcp \
//!     --parent-connection-id <uuid> \
//!     --socket-path <abs path> \
//!     --token <ephemeral secret>
//!
//! All three are required and the binary exits early if any is missing.
//! `--custom-agents` optionally carries the `custom:<id>` slugs registered
//! in the parent, so `delegate_to_agent`'s schema can offer them as targets;
//! `--disabled-agents` optionally names the built-ins to drop from that
//! schema so only agents enabled in settings are advertised.
//! Everything heavyweight — JSON-RPC dispatch, UDS round-trip, MCP tool
//! schema, cancellation tracking — lives in
//! the `codeg_mcp` library (`companion`, `parent_watcher`) and
//! `codeg_protocol::acp::delegation::transport` so it's unit-testable
//! without spawning a process.
//!
//! Stdin lines are dispatched concurrently: synchronous methods
//! (`initialize`, `tools/list`) emit a response inline, `tools/call`
//! spawns a tokio task that drives the UDS round-trip racing a cancel
//! channel, and `notifications/cancelled` wakes the relevant task without
//! blocking the reader. Stdout writes are serialized through a mutex so
//! interleaved frames never corrupt the wire.

use std::future::Future;
use std::io::{self, Write};
use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use codeg_mcp::companion::{
    dispatch_line, drain_and_cancel_all, watch_tool_changes, CompanionContext, CompanionFeatures,
    InflightCalls, JsonRpcResponse, LineAction, SpawnResult,
};
use codeg_mcp::parent_watcher::{wait_for_parent_exit, DEFAULT_POLL_INTERVAL};
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::sync::{Mutex, Notify};

struct Args {
    parent_connection_id: String,
    socket_path: String,
    token: String,
    /// Optional PID of the codeg / codeg-server process that owns this
    /// session. When set, codeg-mcp exits as soon as the parent is gone so
    /// orphaned companions don't keep the binary file locked (Windows
    /// upgrade failure) or hold open a UDS / pipe nobody will ever read
    /// from. Omitted by older parents — backward compatible.
    parent_pid: Option<u32>,
    /// Comma-joined tool groups to expose (e.g.
    /// `delegation,feedback,ask,sessions,automations,taskboard`). Omitted by parents that predate
    /// feature gating; see `CompanionFeatures::parse` (defaults to
    /// delegation-only).
    features: Option<String>,
    /// Comma-joined `custom:<id>` slugs of the custom ACP agents registered
    /// in the parent at injection time, appended to `delegate_to_agent`'s
    /// `agent_type` enum. Omitted when the parent has none (the embedded
    /// builtin-only schema is served unchanged).
    custom_agents: Option<String>,
    /// Comma-joined wire slugs of the built-in agents the user has disabled
    /// in settings, removed from `delegate_to_agent`'s `agent_type` enum so
    /// only launchable targets are advertised. Omitted when nothing is
    /// disabled (disabled customs are simply left out of `--custom-agents`).
    disabled_agents: Option<String>,
}

fn parse_args() -> Result<Option<Args>, String> {
    let mut parent_connection_id = None;
    let mut socket_path = None;
    let mut token = None;
    let mut parent_pid = None;
    let mut features = None;
    let mut custom_agents = None;
    let mut disabled_agents = None;

    let mut iter = std::env::args().skip(1);
    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "--parent-connection-id" => {
                parent_connection_id = Some(
                    iter.next()
                        .ok_or_else(|| "--parent-connection-id requires a value".to_string())?,
                );
            }
            "--socket-path" => {
                socket_path = Some(
                    iter.next()
                        .ok_or_else(|| "--socket-path requires a value".to_string())?,
                );
            }
            "--token" => {
                token = Some(
                    iter.next()
                        .ok_or_else(|| "--token requires a value".to_string())?,
                );
            }
            "--parent-pid" => {
                let raw = iter
                    .next()
                    .ok_or_else(|| "--parent-pid requires a value".to_string())?;
                parent_pid = Some(
                    raw.parse::<u32>()
                        .map_err(|e| format!("--parent-pid must be a u32: {e}"))?,
                );
            }
            "--features" => {
                features = Some(
                    iter.next()
                        .ok_or_else(|| "--features requires a value".to_string())?,
                );
            }
            "--custom-agents" => {
                custom_agents = Some(
                    iter.next()
                        .ok_or_else(|| "--custom-agents requires a value".to_string())?,
                );
            }
            "--disabled-agents" => {
                disabled_agents = Some(
                    iter.next()
                        .ok_or_else(|| "--disabled-agents requires a value".to_string())?,
                );
            }
            "--help" | "-h" => {
                println!(
                    "codeg-mcp --parent-connection-id <uuid> --socket-path <path> --token <secret> [--parent-pid <pid>] [--features delegation,feedback,ask,sessions,tasks,result] [--custom-agents custom:<id>,...] [--disabled-agents <agent>,...]"
                );
                return Ok(None);
            }
            other => return Err(format!("unknown arg: {other}")),
        }
    }
    Ok(Some(Args {
        parent_connection_id: parent_connection_id
            .ok_or_else(|| "missing --parent-connection-id".to_string())?,
        socket_path: socket_path.ok_or_else(|| "missing --socket-path".to_string())?,
        token: token.ok_or_else(|| "missing --token".to_string())?,
        parent_pid,
        features,
        custom_agents,
        disabled_agents,
    }))
}

/// Split an optional comma-joined arg value into its non-empty entries.
fn parse_csv(raw: Option<&str>) -> Vec<String> {
    raw.map(|csv| {
        csv.split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .collect()
    })
    .unwrap_or_default()
}

struct StdioOutput<W> {
    writer: Mutex<W>,
    closed: AtomicBool,
    initialized: Notify,
}

enum WriteOutcome {
    Flushed,
    Closed,
}

impl<W: AsyncWrite + Unpin> StdioOutput<W> {
    fn new(writer: W) -> Self {
        Self {
            writer: Mutex::new(writer),
            closed: AtomicBool::new(false),
            initialized: Notify::new(),
        }
    }

    fn is_closed(&self) -> bool {
        self.closed.load(Ordering::Acquire)
    }

    fn close(&self) {
        self.closed.store(true, Ordering::Release);
    }

    async fn write_response(
        &self,
        resp: &JsonRpcResponse,
        close_on_error: bool,
    ) -> io::Result<WriteOutcome> {
        self.write_json(resp, close_on_error).await
    }

    async fn write_json(
        &self,
        value: &impl serde::Serialize,
        close_on_error: bool,
    ) -> io::Result<WriteOutcome> {
        if self.is_closed() {
            return Ok(WriteOutcome::Closed);
        }
        let mut frame = serde_json::to_vec(value)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, format!("encode: {e}")))?;
        frame.push(b'\n');
        let mut guard = self.writer.lock().await;
        if self.is_closed() {
            return Ok(WriteOutcome::Closed);
        }
        let result = match guard.write_all(&frame).await {
            Ok(()) => guard.flush().await,
            error => error,
        };
        if result.is_err() && close_on_error {
            self.close();
        }
        result.map(|()| WriteOutcome::Flushed)
    }
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> ExitCode {
    // Stderr-only subscriber: stdout is the JSON-RPC protocol channel, and
    // concurrent mcp processes share no log file. No hub/buffer/emitter.
    let _log_guard = codeg_base::logging::init::init_mcp();

    let args = match parse_args() {
        Ok(Some(args)) => args,
        Ok(None) => return ExitCode::SUCCESS,
        Err(e) => {
            let _ = writeln!(std::io::stderr(), "codeg-mcp: {e}");
            return ExitCode::from(2);
        }
    };
    let ctx = CompanionContext {
        parent_connection_id: args.parent_connection_id,
        socket_path: args.socket_path,
        token: args.token,
        features: CompanionFeatures::parse(args.features.as_deref()),
        custom_agents: parse_csv(args.custom_agents.as_deref()),
        disabled_agents: parse_csv(args.disabled_agents.as_deref()),
        assistant_support: Default::default(),
        result_schema: Default::default(),
    };

    let (_, disposition) = run_stdio(&ctx, args.parent_pid).await.policy();
    match disposition {
        ExitDisposition::Return(code) => code,
        ExitDisposition::HardExit(code) => {
            let _ = writeln!(
                io::stderr(),
                "codeg-mcp: parent process exited, shutting down"
            );
            // The runtime cannot cancel tokio's blocking stdin worker.
            std::process::exit(code);
        }
    }
}

async fn parent_watchdog(pid: Option<u32>) {
    match pid {
        Some(pid) => wait_for_parent_exit(pid, DEFAULT_POLL_INTERVAL).await,
        None => std::future::pending().await,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LoopExit {
    ParentExited,
    StdioClosed,
    StdinError,
    StdoutError,
}

#[derive(Debug, PartialEq)]
enum ExitDisposition {
    Return(ExitCode),
    HardExit(i32),
}

impl LoopExit {
    fn policy(self) -> (&'static str, ExitDisposition) {
        use ExitDisposition::{HardExit, Return};
        match self {
            Self::ParentExited => ("parent process exited", HardExit(0)),
            Self::StdioClosed => ("companion stdio closed", Return(ExitCode::SUCCESS)),
            Self::StdinError => ("companion stdin error", Return(ExitCode::from(1))),
            Self::StdoutError => ("companion stdout error", Return(ExitCode::from(1))),
        }
    }
}

async fn run_stdio(ctx: &CompanionContext, parent_pid: Option<u32>) -> LoopExit {
    let stdin = tokio::io::stdin();
    let output = Arc::new(StdioOutput::new(tokio::io::stdout()));
    let inflight = &Arc::new(InflightCalls::new());
    let watcher = ctx.has_negotiated_tools().then(|| {
        let ctx = ctx.clone();
        let output = output.clone();
        tokio::spawn(async move { notify_tool_changes(&ctx, &output).await })
    });
    let exit = run_stdio_with_hooks(
        stdin,
        &output,
        parent_watchdog(parent_pid),
        |line| async move { dispatch_line(ctx, inflight.clone(), &line).await },
        |reason| drain_and_cancel_all(ctx, inflight, reason),
    )
    .await;
    if let Some(watcher) = watcher {
        watcher.abort();
    }
    exit
}

async fn notify_tool_changes<W: AsyncWrite + Unpin>(ctx: &CompanionContext, output: &StdioOutput<W>) {
    output.initialized.notified().await;
    watch_tool_changes(
        |known| ctx.tool_capabilities(Some(known)),
        || async {
            let notification = serde_json::json!({
                "jsonrpc": "2.0",
                "method": "notifications/tools/list_changed",
            });
            matches!(
                output.write_json(&notification, false).await,
                Ok(WriteOutcome::Flushed)
            )
        },
    )
    .await;
}

async fn run_stdio_with_hooks<R, W, D, DFut, CFut>(
    stdin: R,
    output: &Arc<StdioOutput<W>>,
    watchdog: impl Future<Output = ()>,
    dispatch: D,
    drain: impl FnOnce(&'static str) -> CFut,
) -> LoopExit
where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin + Send + 'static,
    D: FnMut(String) -> DFut,
    DFut: Future<Output = LineAction>,
    CFut: Future<Output = ()>,
{
    let exit = {
        let service = serve_stdio(stdin, output, dispatch);
        tokio::pin!(watchdog, service);
        let exit = tokio::select! {
            biased;
            _ = &mut watchdog => LoopExit::ParentExited,
            exit = &mut service => exit,
        };
        if matches!(exit, LoopExit::ParentExited | LoopExit::StdoutError) {
            output.close();
        }
        // Drop the service owner and any writer guard before draining.
        exit
    };
    // If the watchdog interrupts an already claimed 500 ms broker cancel,
    // the host's cancel_by_parent handles it after disconnect.
    drain(exit.policy().0).await;
    exit
}

async fn serve_stdio<R, W, D, DFut>(
    stdin: R,
    stdout: &Arc<StdioOutput<W>>,
    mut dispatch: D,
) -> LoopExit
where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin + Send + 'static,
    D: FnMut(String) -> DFut,
    DFut: Future<Output = LineAction>,
{
    let mut lines = BufReader::new(stdin).lines();
    loop {
        match lines.next_line().await {
            Ok(Some(line)) => {
                // Even buffered blank lines must let the outer watchdog run.
                tokio::task::yield_now().await;
                let line = line.trim().to_string();
                if line.is_empty() {
                    continue;
                }
                let action = dispatch(line).await;
                match action {
                    LineAction::Respond(resp) => {
                        if let Err(e) = stdout.write_response(&resp, true).await {
                            let _ = writeln!(std::io::stderr(), "codeg-mcp: write stdout: {e}");
                            return LoopExit::StdoutError;
                        }
                    }
                    LineAction::Spawn(spawned) => {
                        // Drive the round-trip in a detached task so the
                        // stdin reader stays responsive — the next line may
                        // be a `notifications/cancelled` for THIS request.
                        let stdout = stdout.clone();
                        tokio::spawn(async move {
                            let result = spawned.future.await;
                            relay_spawned(&stdout, result).await;
                        });
                    }
                    LineAction::Silent => {}
                    LineAction::Initialized => stdout.initialized.notify_one(),
                }
            }
            Ok(None) => return LoopExit::StdioClosed,
            Err(e) => {
                let _ = writeln!(io::stderr(), "codeg-mcp: read stdin: {e}");
                return LoopExit::StdinError;
            }
        }
    }
}

async fn relay_spawned<W: AsyncWrite + Unpin>(output: &StdioOutput<W>, result: SpawnResult) {
    let SpawnResult {
        response,
        after_relay,
    } = result;
    let Some(resp) = response else {
        return;
    };
    match (output.write_response(&resp, false).await, after_relay) {
        // Commit feedback delivery only after flushing and releasing the writer.
        (Ok(WriteOutcome::Flushed), Some(after)) => after.await,
        (Err(e), _) => {
            let _ = writeln!(io::stderr(), "codeg-mcp: write stdout: {e}");
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use codeg_mcp::companion::{ok, SpawnedCall};
    use futures_util::{poll, FutureExt};
    use std::cell::Cell;
    use std::pin::{pin, Pin};
    use std::task::{Context, Poll};
    use tokio::io::{duplex, AsyncReadExt, BufWriter, DuplexStream, ReadBuf};
    use tokio::sync::oneshot::{self, error::TryRecvError};

    const FRAME: &[u8] = b"{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":null}\n";
    const REQUESTS: &[u8] = b"spawn\n{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"initialize\"}\n";

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum Case {
        WriteBlocked,
        FlushBlocked,
        WriteError,
        FlushError,
        Lock,
        Dispatch,
        Batch,
        Eof,
        ReadError,
    }

    type Output = Arc<StdioOutput<BufWriter<DuplexStream>>>;

    fn pipe(case: Case, capacity: usize) -> (Output, Option<DuplexStream>) {
        use Case::*;
        let buffer = if matches!(case, FlushBlocked | FlushError) {
            4096
        } else {
            0
        };
        let (writer, reader) = duplex(capacity);
        let output = StdioOutput::new(BufWriter::with_capacity(buffer, writer));
        let reader = (!matches!(case, WriteError | FlushError)).then_some(reader);
        (Arc::new(output), reader)
    }

    fn context() -> CompanionContext {
        CompanionContext {
            parent_connection_id: String::new(),
            socket_path: String::new(),
            token: String::new(),
            features: CompanionFeatures::parse(Some("feedback")),
            custom_agents: vec![],
            disabled_agents: vec![],
            assistant_support: Default::default(),
            result_schema: Default::default(),
        }
    }

    struct FailingRead;

    impl AsyncRead for FailingRead {
        fn poll_read(
            self: Pin<&mut Self>,
            _: &mut Context<'_>,
            _: &mut ReadBuf<'_>,
        ) -> Poll<io::Result<()>> {
            Poll::Ready(Err(io::Error::other("test stdin failure")))
        }
    }

    async fn check_exit(case: Case, code: ExitDisposition) {
        use Case::*;
        let ctx = &context();
        let inflight = &Arc::new(InflightCalls::new());
        let request = r#"{"jsonrpc":"2.0","id":9,"method":"tools/call","params":{"name":"check_user_feedback"}}"#;
        let LineAction::Spawn(call) = dispatch_line(ctx, inflight.clone(), request).await else {
            panic!("expected a pending feedback call");
        };
        let (output, mut reader) = pipe(case, 1);
        let held = (case == Lock).then(|| output.writer.try_lock().unwrap());
        let stdin: Box<dyn AsyncRead + Unpin> = match case {
            Batch => Box::new(&b"request\n\n \n"[..]),
            Eof => Box::new(&b""[..]),
            ReadError => Box::new(FailingRead),
            _ => Box::new(&b"request\n"[..]),
        };
        let parent = matches!(code, ExitDisposition::HardExit(_));
        let (stop, watchdog) = oneshot::channel();
        let dispatched = Cell::new(false);
        let output = &output;
        let mut run = pin!(run_stdio_with_hooks(
            stdin,
            output,
            async {
                if parent {
                    watchdog.await.unwrap();
                } else {
                    parent_watchdog(None).await;
                }
            },
            |_| async {
                dispatched.set(true);
                if case == Dispatch {
                    return std::future::pending().await;
                }
                if case == Batch {
                    return LineAction::Silent;
                }
                LineAction::Respond(ok(1.into(), serde_json::Value::Null))
            },
            |reason| async move {
                let stdout_error = matches!(case, WriteError | FlushError);
                if parent || stdout_error {
                    assert!(output.is_closed(), "{case:?}: output open at drain");
                    assert!(output.writer.try_lock().is_ok(), "writer held: {case:?}");
                }
                if stdout_error {
                    assert_eq!(reason, "companion stdout error");
                }
                drain_and_cancel_all(ctx, inflight, reason).await;
            },
        ));
        if parent && case != Eof {
            assert!(poll!(&mut run).is_pending());
            assert!(poll!(&mut run).is_pending());
            assert!(dispatched.get(), "{case:?}: dispatch not reached");
            if matches!(case, WriteBlocked | FlushBlocked) {
                assert!(output.writer.try_lock().is_err(), "writer free: {case:?}");
                let byte = reader.as_mut().unwrap().read_u8().now_or_never();
                assert!(matches!(byte, Some(Ok(b'{'))));
            }
        }
        let exit = if parent {
            stop.send(()).unwrap();
            drop(held);
            poll!(&mut run)
        } else {
            Poll::Ready(run.await)
        };
        if case == ReadError {
            assert_eq!(exit, Poll::Ready(LoopExit::StdinError));
        }
        let disposition = exit.map(|exit| exit.policy().1);
        assert_eq!(disposition, Poll::Ready(code), "{case:?}");
        let remaining = inflight.drain_all().await;
        assert!(remaining.is_empty(), "{case:?}: cleanup skipped");
        // The cancel signal is ready on the first poll, before any broker I/O.
        let result = call.future.now_or_never().expect("feedback cancellation");
        assert!(result.response.is_none());
        assert!(result.after_relay.is_none());
        if parent {
            let response = ok(1.into(), serde_json::Value::Null);
            let write = output.write_response(&response, false).now_or_never();
            assert!(matches!(write, Some(Ok(WriteOutcome::Closed))));
            assert!(reader.unwrap().read_u8().now_or_never().is_none());
        }
    }

    #[tokio::test]
    async fn watchdog_preempts_blocked_inline_write_flush_lock_and_dispatch() {
        use Case::*;
        for case in [WriteBlocked, FlushBlocked, Lock, Dispatch, Batch] {
            check_exit(case, ExitDisposition::HardExit(0)).await;
        }
    }

    #[tokio::test]
    async fn inline_stdout_error_drains_inflight_before_exit_one() {
        for case in [Case::WriteError, Case::FlushError] {
            check_exit(case, ExitDisposition::Return(ExitCode::from(1))).await;
        }
    }

    #[tokio::test]
    async fn relay_spawned_commits_only_after_flush_and_isolates_errors() {
        use Case::*;
        for (case, respond, closed) in [
            (FlushBlocked, true, false),
            (Eof, false, false),
            (Eof, true, true),
            (WriteError, true, false),
            (FlushError, true, false),
        ] {
            let (output, reader) = pipe(case, FRAME.len() - 1);
            if closed {
                output.close();
            }
            let (commit, mut committed) = oneshot::channel();
            let commit_output = output.clone();
            let result = SpawnResult {
                response: respond.then(|| ok(1.into(), serde_json::Value::Null)),
                after_relay: Some(Box::pin(async move {
                    assert!(commit_output.writer.try_lock().is_ok());
                    commit.send(()).unwrap();
                })),
            };
            if let Some(mut reader) = reader {
                let mut relay = pin!(relay_spawned(&output, result));
                if case == FlushBlocked {
                    assert!(poll!(&mut relay).is_pending());
                    assert_eq!(committed.try_recv(), Err(TryRecvError::Empty));
                    assert_eq!(reader.read_u8().await.unwrap(), b'{');
                }
                relay.await;
                assert_eq!(committed.try_recv().is_ok(), case == FlushBlocked);
                continue;
            }
            let ctx = &context();
            let output = &output;
            let (writer, mut reader) = duplex(4096);
            let replacement = &Cell::new(Some((committed, BufWriter::new(writer))));
            let first = &Cell::new(Some(SpawnedCall {
                request_id: 1.into(),
                request_id_key: "1".into(),
                future: Box::pin(std::future::ready(result)),
            }));
            let exit = run_stdio_with_hooks(
                REQUESTS,
                output,
                parent_watchdog(None),
                |line| async move {
                    if let Some(call) = first.take() {
                        return LineAction::Spawn(call);
                    }
                    let (committed, writer) = replacement.take().unwrap();
                    assert!(committed.await.is_err(), "{case:?} must skip commit");
                    assert!(!output.is_closed());
                    *output.writer.lock().await = writer;
                    dispatch_line(ctx, Arc::default(), &line).await
                },
                |_| async {},
            )
            .await;
            assert_eq!(exit, LoopExit::StdioClosed);
            let mut bytes = [0; 4096];
            let len = reader.read(&mut bytes).now_or_never().unwrap().unwrap();
            let response: JsonRpcResponse = serde_json::from_slice(&bytes[..len]).unwrap();
            assert_eq!(response.id, 2);
            assert_eq!(response.result.unwrap()["serverInfo"]["name"], "codeg-mcp");
        }
    }

    #[tokio::test]
    async fn stdio_exit_modes_preserve_no_parent_pid_and_exit_codes() {
        use ExitDisposition::{HardExit, Return};
        check_exit(Case::Eof, Return(ExitCode::SUCCESS)).await;
        check_exit(Case::ReadError, Return(ExitCode::from(1))).await;
        check_exit(Case::Eof, HardExit(0)).await;
    }

}
