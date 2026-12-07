//! Canonical lifecycle ownership for one agent run.
//!
//! Every entry point (headless, Web, remote, and child agents) starts work
//! through [`RunController`]. The controller owns the root cancellation token,
//! the ordered event relay, the top-level task, and the exactly-once terminal
//! commit.

use std::future::Future;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Instant;

use nonoclaw_core::{
    AppError, Error, EventEnvelope, MessageContent, RunEvent, RunId, TechnicalStatus,
};
use serde::{Deserialize, Serialize};
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

use crate::loop_::{FinalResult, QueryEngine, RunFinishReason};
use crate::trace::TraceCollector;

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct RunLimits {
    pub max_turns: u32,
    pub max_budget_usd: Option<f64>,
    pub context_window: Option<usize>,
    pub wall_time_limit_seconds: Option<u64>,
}

/// Immutable identity and shared cancellation/ordering state for one run.
#[derive(Clone)]
pub struct RunContext {
    pub run_id: RunId,
    pub parent_run_id: Option<RunId>,
    pub session_id: String,
    pub cwd: PathBuf,
    pub model: String,
    pub limits: RunLimits,
    pub cancel: CancellationToken,
    pub trace: TraceCollector,
    /// Whether live events streamed to the transport (WS consumers) are
    /// redacted. When false (local history redaction opt-out), the trace
    /// export also keeps the raw event — see `recorded_envelope`.
    pub redact_transport: bool,
    sequence: Arc<AtomicU64>,
    cancel_reason: Arc<Mutex<Option<String>>>,
}

impl std::fmt::Debug for RunContext {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RunContext")
            .field("run_id", &self.run_id)
            .field("session_id", &self.session_id)
            .field("cwd", &self.cwd)
            .field("model", &self.model)
            .field("limits", &self.limits)
            .field("cancelled", &self.cancel.is_cancelled())
            .finish()
    }
}

impl RunContext {
    /// Builder counterpart to [`RunContext::redact_transport`] for call sites
    /// that construct the context inline (`RunContext::new(..)` chains).
    pub fn with_transport_redaction(mut self, redact: bool) -> Self {
        self.redact_transport = redact;
        self
    }

    pub fn new(
        session_id: impl Into<String>,
        cwd: PathBuf,
        model: impl Into<String>,
        limits: RunLimits,
    ) -> Self {
        Self::with_cancel(
            session_id,
            cwd,
            model,
            limits,
            CancellationToken::new(),
            None,
        )
    }

    fn with_cancel(
        session_id: impl Into<String>,
        cwd: PathBuf,
        model: impl Into<String>,
        limits: RunLimits,
        cancel: CancellationToken,
        parent_run_id: Option<RunId>,
    ) -> Self {
        Self {
            run_id: uuid::Uuid::new_v4().to_string(),
            parent_run_id,
            session_id: session_id.into(),
            cwd,
            model: model.into(),
            limits,
            cancel,
            trace: TraceCollector::default(),
            redact_transport: true,
            sequence: Arc::new(AtomicU64::new(0)),
            cancel_reason: Arc::new(Mutex::new(None)),
        }
    }

    /// Create an independently identified child run whose cancellation token is
    /// rooted in this run. Cancelling the parent therefore cancels every child,
    /// while a child can finish/cancel without affecting its siblings.
    pub fn child(
        &self,
        session_id: impl Into<String>,
        cwd: PathBuf,
        model: impl Into<String>,
        limits: RunLimits,
    ) -> Self {
        let mut child = Self::with_cancel(
            session_id,
            cwd,
            model,
            limits,
            self.cancel.child_token(),
            Some(self.run_id.clone()),
        );
        child.trace = self.trace.clone();
        child.redact_transport = self.redact_transport;
        child
    }

    pub fn next_sequence(&self) -> u64 {
        self.sequence.fetch_add(1, Ordering::SeqCst) + 1
    }

    pub fn envelope(&self, event: RunEvent) -> EventEnvelope {
        EventEnvelope::new(
            self.run_id.clone(),
            self.parent_run_id.clone(),
            self.session_id.clone(),
            0,
            self.next_sequence(),
            event,
        )
    }

    /// Envelope copy for trace recording and transport. Redacted unless the
    /// caller opted out of local history redaction (`redact_transport`),
    /// in which case the raw event is kept for both sinks — the local
    /// session jsonl replays what the user saw live.
    pub fn recorded_envelope(&self, event: RunEvent) -> EventEnvelope {
        let envelope = self.envelope(event.clone());
        if self.redact_transport {
            envelope
        } else {
            envelope.with_event(event)
        }
    }

    pub fn cancel(&self, reason: impl Into<String>) {
        let reason = reason.into();
        let mut current = self.cancel_reason.lock().unwrap();
        if current.is_none() {
            *current = Some(reason);
        }
        drop(current);
        self.cancel.cancel();
    }

    pub fn cancellation_reason(&self) -> Option<String> {
        self.cancel_reason.lock().unwrap().clone()
    }
}

/// Backward-compatible name for the canonical core envelope.
pub type SequencedEngineEvent = EventEnvelope;

fn is_stream_delta(event: &RunEvent) -> bool {
    matches!(
        event,
        RunEvent::TextDelta { .. }
            | RunEvent::ThinkingDelta { .. }
            | RunEvent::ThinkingState { active: true, .. }
    )
}

async fn forward_after_cancel<F, Fut>(
    announced: &AtomicBool,
    delivered_cancel: &mut bool,
    event: EventEnvelope,
    consume: &mut F,
) where
    F: FnMut(EventEnvelope) -> Fut,
    Fut: Future<Output = ()>,
{
    if matches!(event.event, RunEvent::CancellationRequested { .. }) {
        if *delivered_cancel {
            return;
        }
        *delivered_cancel = true;
        announced.store(true, Ordering::SeqCst);
        consume(event).await;
        return;
    }
    if is_stream_delta(&event.event) {
        return;
    }
    consume(event).await;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunTerminalStatus {
    Done,
    Cancelled,
    Error,
}

/// The one authoritative terminal record for a run.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RunTerminal {
    pub run_id: RunId,
    pub session_id: String,
    pub sequence: u64,
    pub status: RunTerminalStatus,
    pub reason: RunFinishReason,
    pub result: Option<FinalResult>,
}

impl RunTerminal {
    /// Cumulative token usage for the run (zero for cancelled/error runs
    /// which carry no `FinalResult`). Backs `write_run_outcome` cache stats.
    pub fn usage(&self) -> nonoclaw_core::usage::Usage {
        self.result
            .as_ref()
            .map(|value| value.usage)
            .unwrap_or_default()
    }

    /// Provider wire dialect for the run (from the run's `FinalResult`).
    /// Lets `write_run_outcome` record which cache-token semantics the raw
    /// counters use; `Default` (Anthropic) for runs without a result payload.
    pub fn api_format(&self) -> nonoclaw_api::ApiFormat {
        self.result
            .as_ref()
            .map(|value| value.api_format)
            .unwrap_or_default()
    }
}

#[derive(Clone)]
pub struct RunController {
    context: RunContext,
    terminal: Arc<OnceLock<RunTerminal>>,
    started: Arc<AtomicBool>,
}

impl RunController {
    pub fn new(context: RunContext) -> Self {
        Self {
            context,
            terminal: Arc::new(OnceLock::new()),
            started: Arc::new(AtomicBool::new(false)),
        }
    }

    pub fn for_engine(engine: &QueryEngine, cwd: PathBuf) -> Self {
        Self::new(engine.run_context(cwd))
    }

    pub fn context(&self) -> &RunContext {
        &self.context
    }

    pub fn cancel(&self, reason: impl Into<String>) {
        self.context.cancel(reason);
    }

    pub fn terminal(&self) -> Option<&RunTerminal> {
        self.terminal.get()
    }

    fn commit(
        &self,
        status: RunTerminalStatus,
        reason: RunFinishReason,
        result: Option<FinalResult>,
    ) -> RunTerminal {
        let sequence = self.context.next_sequence();
        if !self
            .context
            .trace
            .snapshot()
            .last()
            .is_some_and(|event| matches!(&event.event, RunEvent::RunFinished { .. }))
        {
            self.context.trace.record(
                self.context.recorded_envelope(RunEvent::RunFinished {
                    status: match status {
                        RunTerminalStatus::Done => TechnicalStatus::Succeeded,
                        RunTerminalStatus::Cancelled => TechnicalStatus::Cancelled,
                        RunTerminalStatus::Error => TechnicalStatus::Failed,
                    },
                    reason: format!("{reason:?}"),
                    duration_ms: 0,
                    turns: result.as_ref().map(|value| value.turns).unwrap_or(0),
                    usage: result
                        .as_ref()
                        .map(|value| {
                            nonoclaw_api::normalize_usage_to_anthropic_shape(
                                &value.usage,
                                value.api_format,
                            )
                        })
                        .unwrap_or_default(),
                }),
            );
        }
        let candidate = RunTerminal {
            run_id: self.context.run_id.clone(),
            session_id: self.context.session_id.clone(),
            sequence,
            status,
            reason,
            result,
        };
        let _ = self.terminal.set(candidate);
        self.terminal
            .get()
            .expect("terminal set by this or a concurrent committer")
            .clone()
    }

    /// Spawn the engine and its ordered event consumer under this controller.
    /// The returned handle is the sole owner of the top-level supervisor task.
    pub fn start<F, Fut>(
        &self,
        mut engine: QueryEngine,
        user_content: MessageContent,
        mut consume: F,
    ) -> RunHandle
    where
        F: FnMut(SequencedEngineEvent) -> Fut + Send + 'static,
        Fut: Future<Output = ()> + Send + 'static,
    {
        assert!(
            !self.started.swap(true, Ordering::SeqCst),
            "RunController can start only one top-level run"
        );

        let controller = self.clone();
        let context = self.context.clone();
        let trace_session = engine.trace_session();
        let (event_tx, mut event_rx) = tokio::sync::mpsc::unbounded_channel();
        let cancel_announced = Arc::new(AtomicBool::new(false));
        let consumer_context = context.clone();
        let consumer_announced = Arc::clone(&cancel_announced);
        let consumer = tokio::spawn(async move {
            let mut delivered_cancel = false;
            let mut cutoff_done = false;
            loop {
                tokio::select! {
                    biased;
                    _ = consumer_context.cancel.cancelled(), if !cutoff_done => {
                        cutoff_done = true;
                        while let Ok(event) = event_rx.try_recv() {
                            forward_after_cancel(
                                &consumer_announced,
                                &mut delivered_cancel,
                                event,
                                &mut consume,
                            )
                            .await;
                        }
                        if !delivered_cancel
                            && !consumer_announced.swap(true, Ordering::SeqCst)
                        {
                            let reason = consumer_context
                                .cancellation_reason()
                                .unwrap_or_else(|| "run cancellation requested".into());
                            let envelope = consumer_context.recorded_envelope(
                                RunEvent::CancellationRequested { reason },
                            );
                            consumer_context.trace.record(envelope.clone());
                            consume(envelope).await;
                            delivered_cancel = true;
                        }
                    }
                    event = event_rx.recv() => {
                        let Some(event) = event else { break };
                        if consumer_context.cancel.is_cancelled() {
                            forward_after_cancel(
                                &consumer_announced,
                                &mut delivered_cancel,
                                event,
                                &mut consume,
                            )
                            .await;
                        } else {
                            consume(event).await;
                        }
                    }
                }
            }
        });

        let engine_context = context.clone();
        let epilogue_announced = Arc::clone(&cancel_announced);
        let engine_task = tokio::spawn(async move {
            let started = Instant::now();
            let result = engine
                .run_with_context(user_content, &engine_context, |event| {
                    // One envelope per event feeds both sinks: trace export and
                    // the transport stream. It is redacted unless the caller
                    // opted out of local history redaction.
                    let envelope = engine_context.recorded_envelope(event.clone());
                    engine_context.trace.record(envelope.clone());
                    let _ = event_tx.send(envelope);
                })
                .await;
            if let Err(error) = &result {
                let cancelled =
                    engine_context.cancel.is_cancelled() || matches!(error, Error::Cancelled);
                let mut terminal_events = Vec::new();
                if cancelled {
                    if !epilogue_announced.swap(true, Ordering::SeqCst) {
                        terminal_events.push(RunEvent::CancellationRequested {
                            reason: engine_context
                                .cancellation_reason()
                                .unwrap_or_else(|| "run cancellation requested".into()),
                        });
                    }
                } else {
                    let safe = AppError::from_core(error, "run");
                    terminal_events.push(RunEvent::RunError {
                        code: format!("{:?}", safe.code).to_lowercase(),
                        operation: safe.operation.clone(),
                        retryable: safe.retryable,
                        message: safe.message.clone(),
                    });
                }
                let safe_reason = if cancelled {
                    "run cancelled".to_string()
                } else {
                    AppError::from_core(error, "run").message
                };
                terminal_events.push(RunEvent::RunFinished {
                    status: if cancelled {
                        TechnicalStatus::Cancelled
                    } else {
                        TechnicalStatus::Failed
                    },
                    reason: safe_reason,
                    duration_ms: started.elapsed().as_millis() as u64,
                    turns: 0,
                    usage: Default::default(),
                });
                for event in terminal_events {
                    let envelope = engine_context.recorded_envelope(event);
                    engine_context.trace.record(envelope.clone());
                    let _ = event_tx.send(envelope);
                }
            }
            (engine, result)
        });

        let supervisor = tokio::spawn(async move {
            let engine_join = engine_task.await;
            let consumer_join = consumer.await;

            // One owner persists every terminal path exactly once. The cloned
            // session actor survives engine-task panics, while the shared
            // context still contains every envelope recorded before failure.
            QueryEngine::persist_run_trace_to(trace_session.as_ref(), &context).await;

            if let Err(_consumer_error) = consumer_join {
                let engine = match engine_join {
                    Ok((engine, _)) => Some(engine),
                    Err(_) => None,
                };
                let terminal = controller.commit(
                    RunTerminalStatus::Error,
                    RunFinishReason::Error {
                        message: "event delivery failed".into(),
                        retryable: false,
                        status: None,
                    },
                    None,
                );
                return RunCompletion { engine, terminal };
            }

            match engine_join {
                Ok((engine, Ok(result))) => {
                    let reason = result.finish_reason.clone();
                    let terminal = controller.commit(RunTerminalStatus::Done, reason, Some(result));
                    RunCompletion {
                        engine: Some(engine),
                        terminal,
                    }
                }
                Ok((engine, Err(error))) => {
                    let cancelled =
                        context.cancel.is_cancelled() || matches!(error, Error::Cancelled);
                    let (status, reason) = if cancelled {
                        (
                            RunTerminalStatus::Cancelled,
                            RunFinishReason::Cancelled {
                                reason: context
                                    .cancellation_reason()
                                    .unwrap_or_else(|| "run cancellation requested".into()),
                            },
                        )
                    } else {
                        let retryable = error.is_retryable();
                        let status = match &error {
                            Error::Api { status, .. } => Some(*status),
                            _ => None,
                        };
                        (
                            RunTerminalStatus::Error,
                            RunFinishReason::Error {
                                message: AppError::from_core(&error, "run").message,
                                retryable,
                                status,
                            },
                        )
                    };
                    let terminal = controller.commit(status, reason, None);
                    RunCompletion {
                        engine: Some(engine),
                        terminal,
                    }
                }
                Err(_join_error) => {
                    let reason = RunFinishReason::Error {
                        message: "run task failed".into(),
                        retryable: false,
                        status: None,
                    };
                    let terminal = controller.commit(RunTerminalStatus::Error, reason, None);
                    RunCompletion {
                        engine: None,
                        terminal,
                    }
                }
            }
        });

        RunHandle {
            controller: self.clone(),
            supervisor,
        }
    }
}

pub struct RunCompletion {
    pub engine: Option<QueryEngine>,
    pub terminal: RunTerminal,
}

pub struct RunHandle {
    controller: RunController,
    supervisor: JoinHandle<RunCompletion>,
}

impl RunHandle {
    pub fn controller(&self) -> &RunController {
        &self.controller
    }

    pub fn cancel(&self, reason: impl Into<String>) {
        self.controller.cancel(reason);
    }

    pub async fn wait(self) -> RunCompletion {
        match self.supervisor.await {
            Ok(completion) => completion,
            Err(_error) => {
                let terminal = self.controller.commit(
                    RunTerminalStatus::Error,
                    RunFinishReason::Error {
                        message: "run supervisor failed".into(),
                        retryable: false,
                        status: None,
                    },
                    None,
                );
                RunCompletion {
                    engine: None,
                    terminal,
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn contexts_have_unique_ids_and_parent_cancellation_reaches_children() {
        let parent = RunContext::new(
            "session-parent",
            PathBuf::from("/tmp"),
            "model",
            RunLimits::default(),
        );
        let child = parent.child(
            "session-child",
            PathBuf::from("/tmp"),
            "model",
            RunLimits::default(),
        );
        assert_ne!(parent.run_id, child.run_id);
        assert_eq!(parent.session_id, "session-parent");
        assert_eq!(child.session_id, "session-child");
        parent.cancel("user requested cancellation");
        assert!(parent.cancel.is_cancelled());
        assert!(child.cancel.is_cancelled());
        assert_eq!(
            parent.cancellation_reason().as_deref(),
            Some("user requested cancellation")
        );
    }

    #[tokio::test]
    async fn event_sequence_is_unique_under_concurrency() {
        let context = RunContext::new(
            "session",
            PathBuf::from("/tmp"),
            "model",
            RunLimits::default(),
        );
        let mut tasks = Vec::new();
        for _ in 0..64 {
            let context = context.clone();
            tasks.push(tokio::spawn(async move { context.next_sequence() }));
        }
        let mut values = Vec::new();
        for task in tasks {
            values.push(task.await.unwrap());
        }
        values.sort_unstable();
        assert_eq!(values, (1..=64).collect::<Vec<_>>());
    }

    #[test]
    fn child_context_inherits_transport_redaction_flag() {
        let parent = RunContext::new(
            "session-parent",
            PathBuf::from("/tmp"),
            "model",
            RunLimits::default(),
        )
        .with_transport_redaction(false);
        assert!(!parent.redact_transport);
        let child = parent.child(
            "session-child",
            PathBuf::from("/tmp"),
            "model",
            RunLimits::default(),
        );
        assert!(!child.redact_transport);
    }

    #[tokio::test]
    async fn transport_opt_out_sends_raw_events_and_trace_persists_plaintext() {
        use std::sync::Arc;

        let sse = concat!(
            "event: message_start\ndata: {\"message\":{\"id\":\"msg_x\",\"model\":\"fixture-model\",\"usage\":{\"input_tokens\":3,\"output_tokens\":0}}}\n\n",
            "event: content_block_start\ndata: {\"index\":0,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\n",
            "event: content_block_delta\ndata: {\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"path is /Users/baohx/secret\"}}\n\n",
            "event: content_block_stop\ndata: {\"index\":0}\n\n",
            "event: message_delta\ndata: {\"delta\":{\"stop_reason\":\"end_turn\"},\"usage\":{\"output_tokens\":4}}\n\n",
            "event: message_stop\ndata: {}\n\n"
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let fixture = tokio::spawn(async move {
            use tokio::io::{AsyncReadExt, AsyncWriteExt};
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut buf = [0_u8; 8192];
            let mut request = Vec::new();
            loop {
                let read = stream.read(&mut buf).await.unwrap();
                if read == 0 {
                    break;
                }
                request.extend_from_slice(&buf[..read]);
                if request.windows(4).any(|w| w == b"\r\n\r\n") {
                    break;
                }
            }
            let response = format!(
                "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{}",
                sse.len(),
                sse
            );
            stream.write_all(response.as_bytes()).await.unwrap();
        });
        let client = Arc::new(
            nonoclaw_api::Client::new(Some("fixture-key".into()), None, format!("http://{addr}"))
                .unwrap(),
        );
        let (registry, todos) = nonoclaw_tools::register_all();
        let options = crate::loop_::EngineOptions {
            model: "fixture-model".into(),
            max_turns: 1,
            auto_compact: false,
            ..Default::default()
        };
        let engine = QueryEngine::new(client, Arc::new(registry), todos, options);
        let cwd = std::env::temp_dir().join(format!("nonoclaw-run-raw-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&cwd).unwrap();
        let controller = RunController::new(
            RunContext::new(
                "session",
                cwd.clone(),
                "fixture-model",
                RunLimits::default(),
            )
            .with_transport_redaction(false),
        );
        let transport = Arc::new(Mutex::new(Vec::<EventEnvelope>::new()));
        let captured = Arc::clone(&transport);
        let handle = controller.start(
            engine,
            MessageContent::from_text("say the secret path"),
            move |event| {
                let captured = Arc::clone(&captured);
                async move {
                    captured.lock().unwrap().push(event);
                }
            },
        );
        let completion = tokio::time::timeout(std::time::Duration::from_secs(5), handle.wait())
            .await
            .expect("run must finish");
        fixture.await.unwrap();

        assert_eq!(completion.terminal.status, RunTerminalStatus::Done);
        // Transport copy is raw: the model's text containing /Users/... flows
        // through unredacted.
        let transport_events = transport.lock().unwrap();
        let raw_text = transport_events
            .iter()
            .filter_map(|event| match &event.event {
                RunEvent::TextDelta { text } => Some(text.clone()),
                _ => None,
            })
            .collect::<String>();
        assert!(
            raw_text.contains("/Users/baohx/secret"),
            "transport copy must keep the raw path, got: {raw_text}"
        );
        // Trace copy is raw too when the caller opted out: the local session
        // jsonl replays what the user saw live (user-set localHistoryRedaction
        // semantics, 2026-10-16).
        let trace = controller.context().trace.snapshot();
        assert!(!trace.is_empty());
        let serialized = serde_json::to_string(&trace).unwrap();
        assert!(
            serialized.contains("/Users/baohx/secret"),
            "trace snapshot must keep the raw path when redaction is opted out"
        );
        std::fs::remove_dir_all(&cwd).ok();
    }

    #[tokio::test]
    async fn cancelling_controller_stops_inflight_provider_and_commits_cancelled_once() {
        use std::sync::Arc;
        use std::time::Duration;

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let fixture = tokio::spawn(async move {
            if let Ok((stream, _)) = listener.accept().await {
                let _stream = stream;
                tokio::time::sleep(Duration::from_secs(30)).await;
            }
        });
        let client = Arc::new(
            nonoclaw_api::Client::new(Some("fixture-key".into()), None, format!("http://{addr}"))
                .unwrap(),
        );
        let (registry, todos) = nonoclaw_tools::register_all();
        let options = crate::loop_::EngineOptions {
            model: "fixture-model".into(),
            max_turns: 1,
            auto_compact: false,
            ..Default::default()
        };
        let engine = QueryEngine::new(client, Arc::new(registry), todos, options);
        let cwd =
            std::env::temp_dir().join(format!("nonoclaw-run-cancel-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&cwd).unwrap();
        let controller = RunController::for_engine(&engine, cwd);
        let events = Arc::new(Mutex::new(Vec::<EventEnvelope>::new()));
        let captured = Arc::clone(&events);
        let handle = controller.start(
            engine,
            MessageContent::from_text("wait for cancellation"),
            move |event| {
                let captured = Arc::clone(&captured);
                async move {
                    captured.lock().unwrap().push(event);
                }
            },
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
        handle.cancel("test cancellation");
        let completion = tokio::time::timeout(Duration::from_secs(3), handle.wait())
            .await
            .expect("cancelled run must finish promptly");
        fixture.abort();

        assert_eq!(completion.terminal.status, RunTerminalStatus::Cancelled);
        assert!(matches!(
            completion.terminal.reason,
            RunFinishReason::Cancelled { ref reason } if reason == "test cancellation"
        ));
        assert_eq!(
            controller.terminal().unwrap().sequence,
            completion.terminal.sequence
        );
        let events = events.lock().unwrap();
        assert!(events.iter().any(|event| matches!(
            &event.event,
            RunEvent::CancellationRequested { reason } if reason == "test cancellation"
        )));
        assert!(matches!(
            events.last().map(|event| &event.event),
            Some(RunEvent::RunFinished {
                status: TechnicalStatus::Cancelled,
                ..
            })
        ));
        assert!(events
            .windows(2)
            .all(|pair| pair[0].sequence < pair[1].sequence));
    }

    #[tokio::test]
    async fn cancel_during_thinking_flood_stops_deltas_before_backlog_is_applied() {
        use std::sync::Arc;
        use std::time::Duration;

        const THINKING_FLOOD: usize = 40;
        const TEXT_FLOOD: usize = 20;

        let mut sse = String::new();
        sse.push_str(
            "event: message_start\ndata: {\"message\":{\"id\":\"msg_think\",\"model\":\"fixture-model\",\"usage\":{\"input_tokens\":1,\"output_tokens\":0}}}\n\n",
        );
        sse.push_str(
            "event: content_block_start\ndata: {\"index\":0,\"content_block\":{\"type\":\"thinking\",\"thinking\":\"\"}}\n\n",
        );
        sse.push_str(
            "event: content_block_delta\ndata: {\"index\":0,\"delta\":{\"type\":\"thinking_delta\",\"thinking\":\"K\"}}\n\n",
        );
        for _ in 0..THINKING_FLOOD {
            sse.push_str(
                "event: content_block_delta\ndata: {\"index\":0,\"delta\":{\"type\":\"thinking_delta\",\"thinking\":\"Z\"}}\n\n",
            );
        }
        sse.push_str("event: content_block_stop\ndata: {\"index\":0}\n\n");
        sse.push_str(
            "event: content_block_start\ndata: {\"index\":1,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\n",
        );
        for _ in 0..TEXT_FLOOD {
            sse.push_str(
                "event: content_block_delta\ndata: {\"index\":1,\"delta\":{\"type\":\"text_delta\",\"text\":\"T\"}}\n\n",
            );
        }

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let fixture = tokio::spawn(async move {
            use tokio::io::{AsyncReadExt, AsyncWriteExt};
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut buf = [0_u8; 8192];
            let mut request = Vec::new();
            loop {
                let read = socket.read(&mut buf).await.unwrap();
                if read == 0 {
                    return;
                }
                request.extend_from_slice(&buf[..read]);
                if request.windows(4).any(|window| window == b"\r\n\r\n") {
                    break;
                }
            }
            let chunk = format!("{:X}\r\n{}\r\n", sse.len(), sse);
            let response = format!(
                "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ntransfer-encoding: chunked\r\nconnection: close\r\n\r\n{chunk}"
            );
            socket.write_all(response.as_bytes()).await.unwrap();
            socket.flush().await.unwrap();
            tokio::time::sleep(Duration::from_secs(30)).await;
        });

        let client = Arc::new(
            nonoclaw_api::Client::new(Some("fixture-key".into()), None, format!("http://{addr}"))
                .unwrap(),
        );
        let (registry, todos) = nonoclaw_tools::register_all();
        let options = crate::loop_::EngineOptions {
            model: "fixture-model".into(),
            max_turns: 1,
            auto_compact: false,
            ..Default::default()
        };
        let engine = QueryEngine::new(client, Arc::new(registry), todos, options);
        let cwd = std::env::temp_dir().join(format!(
            "nonoclaw-run-think-cancel-{}",
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir_all(&cwd).unwrap();
        let controller = RunController::for_engine(&engine, cwd.clone());
        let events = Arc::new(Mutex::new(Vec::<EventEnvelope>::new()));
        let captured = Arc::clone(&events);
        let cancel_controller = controller.clone();
        let handle = controller.start(
            engine,
            MessageContent::from_text("think then stop"),
            move |event| {
                let captured = Arc::clone(&captured);
                let cancel_controller = cancel_controller.clone();
                async move {
                    let is_kept_thinking = matches!(
                        &event.event,
                        RunEvent::ThinkingDelta { text, .. } if text == "K"
                    );
                    captured.lock().unwrap().push(event);
                    if is_kept_thinking {
                        cancel_controller.cancel("test cancellation");
                    }
                }
            },
        );
        let completion = tokio::time::timeout(Duration::from_secs(5), handle.wait())
            .await
            .expect("cancelled thinking flood must finish");
        fixture.abort();

        assert_eq!(completion.terminal.status, RunTerminalStatus::Cancelled);
        let events = events.lock().unwrap();
        let cancel_at = events
            .iter()
            .position(|event| {
                matches!(
                    &event.event,
                    RunEvent::CancellationRequested { reason } if reason == "test cancellation"
                )
            })
            .expect("CancellationRequested is visible without applying the thinking backlog");
        let thinking_before: Vec<&str> = events[..cancel_at]
            .iter()
            .filter_map(|event| match &event.event {
                RunEvent::ThinkingDelta { text, .. } => Some(text.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(
            thinking_before,
            ["K"],
            "partial thinking received before cancel must remain, later thinking must not be applied first"
        );
        assert!(
            events[cancel_at + 1..].iter().all(|event| {
                !matches!(
                    &event.event,
                    RunEvent::ThinkingDelta { .. }
                        | RunEvent::TextDelta { .. }
                        | RunEvent::ThinkingState { active: true, .. }
                )
            }),
            "no thinking or text deltas after CancellationRequested"
        );
        assert_eq!(
            events
                .iter()
                .filter(|event| matches!(event.event, RunEvent::TextDelta { .. }))
                .count(),
            0,
            "text deltas queued with the thinking flood must not be sent"
        );
        assert!(
            events.iter().any(|event| matches!(
                &event.event,
                RunEvent::ThinkingState { active: false, .. }
            )),
            "non-delta terminal thinking state still arrives"
        );
        assert_eq!(
            events
                .iter()
                .filter(|event| matches!(event.event, RunEvent::CancellationRequested { .. }))
                .count(),
            1
        );
        assert!(matches!(
            events.last().map(|event| &event.event),
            Some(RunEvent::RunFinished {
                status: TechnicalStatus::Cancelled,
                ..
            })
        ));
        assert!(events
            .windows(2)
            .all(|pair| pair[0].sequence < pair[1].sequence));
        std::fs::remove_dir_all(&cwd).ok();
    }

    #[tokio::test]
    async fn terminal_commit_is_exactly_once_during_cancel_error_race() {
        let controller = RunController::new(RunContext::new(
            "session",
            PathBuf::from("/tmp"),
            "model",
            RunLimits::default(),
        ));
        let a = controller.clone();
        let b = controller.clone();
        let first = tokio::spawn(async move {
            a.commit(
                RunTerminalStatus::Cancelled,
                RunFinishReason::Cancelled {
                    reason: "cancel".into(),
                },
                None,
            )
        });
        let second = tokio::spawn(async move {
            b.commit(
                RunTerminalStatus::Error,
                RunFinishReason::Error {
                    message: "late error".into(),
                    retryable: false,
                    status: None,
                },
                None,
            )
        });
        let left = first.await.unwrap();
        let right = second.await.unwrap();
        assert_eq!(left.sequence, right.sequence);
        assert_eq!(left.status, right.status);
        assert_eq!(controller.terminal().unwrap().sequence, left.sequence);
    }
}
