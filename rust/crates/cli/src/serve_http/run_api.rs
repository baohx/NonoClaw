//! `POST /api/run` — REST endpoint for launching an agent run without a
//! WebSocket connection (Factor 6).
//!
//! Accepts a JSON body with a prompt and optional session/model parameters.
//! Returns a streaming NDJSON response (one JSON object per line) containing
//! the same engine events as the WebSocket protocol. When the run completes,
//! a final `done` or `error` object is emitted and the stream closes.
//!
//! Permission requests and questions are auto-denied (for safety in headless
//! REST contexts). Use `permission_mode: "auto"` or `"bypassPermissions"` in
//! the request body or settings to allow autonomous operation.

use std::collections::HashMap;
use std::sync::Arc;

use axum::body::Body;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::Response;
use serde::Deserialize;
use tokio::sync::mpsc;

use nonoclaw_core::{MessageContent, PermissionDecision, PermissionMode};
use nonoclaw_engine::{
    ClientPurpose, ConfigSource, QueryEngine, RunConfigOverrides, RunController, RunTerminalStatus,
};

use super::connection::AppState;
use super::session_hub::{create_new_session, resume_session, valid_session_id, CancelRunResult};

/// Request body for `POST /api/run`.
#[derive(Debug, Deserialize)]
pub struct RunRequest {
    /// The user prompt to send to the agent.
    pub prompt: String,
    /// Resume an existing session by id. If omitted, a new session is created.
    #[serde(default)]
    pub session_id: Option<String>,
    /// Model name override. Falls back to the server's active model.
    #[serde(default)]
    pub model: Option<String>,
    /// Maximum turns for this run.
    #[serde(default)]
    pub max_turns: Option<u32>,
    /// Reasoning effort for the selected model; must be one of the model's
    /// declared `reasoningEfforts` (falls back to the model default otherwise).
    #[serde(default)]
    pub reasoning_effort: Option<String>,
    /// Additional system prompt text appended for this run.
    #[serde(default)]
    pub append_system_prompt: Option<String>,
    /// Template arguments ($1, $2, ...) to substitute.
    #[serde(default)]
    pub arguments: Option<String>,
    /// Permission mode for this run. Defaults to the server's configured mode.
    /// Use "auto" or "bypassPermissions" for fully autonomous REST runs.
    #[serde(default)]
    pub permission_mode: Option<String>,
    /// Internal-only: mark this run as a background AutoDream consolidation so
    /// the created session is tagged and skipped by auto-resume. HTTP JSON
    /// cannot set this flag; the in-process scheduler constructs it directly.
    #[serde(default, skip_deserializing)]
    pub dream: bool,
}

/// Individual NDJSON line emitted by the streaming endpoint.
#[derive(Debug, serde::Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum RunStreamItem {
    Event {
        #[serde(flatten)]
        envelope: nonoclaw_engine::EventEnvelope,
    },
    Done {
        run_id: String,
        session_id: String,
        session_revision: u64,
        text: String,
        usage: serde_json::Value,
        turns: u32,
        stop_reason: Option<String>,
        /// Short finish label derived from `terminal.reason` ("completed",
        /// "max_turns", "budget_exceeded", "context_limit"). Lets in-process
        /// consumers (the dream scheduler) distinguish a clean end_turn from
        /// a MaxTurns truncation without re-parsing stop_reason.
        finish: String,
    },
    Error {
        run_id: String,
        session_id: String,
        message: String,
        retryable: bool,
    },
}

pub async fn run_handler(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
    axum::Json(req): axum::Json<RunRequest>,
) -> Response {
    if !state.control_authorized(&headers, query.get("token").map(String::as_str)) {
        return super::http_error::error_response(
            StatusCode::UNAUTHORIZED,
            nonoclaw_core::AppError::new(
                nonoclaw_core::ErrorCode::Authentication,
                "a valid local ticket or access token is required",
                false,
                "rest_run_auth",
            ),
        );
    }
    run_handler_inner(state, req, None).await
}

pub async fn cancel_handler(
    State(state): State<Arc<AppState>>,
    Path(session_id): Path<String>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    if !state.control_authorized(&headers, query.get("token").map(String::as_str)) {
        return super::http_error::error_response(
            StatusCode::UNAUTHORIZED,
            nonoclaw_core::AppError::new(
                nonoclaw_core::ErrorCode::Authentication,
                "a valid local ticket or access token is required",
                false,
                "rest_cancel_auth",
            ),
        );
    }
    if !valid_session_id(&session_id) {
        return super::http_error::error_response(
            StatusCode::BAD_REQUEST,
            nonoclaw_core::AppError::new(
                nonoclaw_core::ErrorCode::InvalidRequest,
                "invalid session id",
                false,
                "rest_cancel_session",
            ),
        );
    }

    match state
        .session_hub
        .cancel_run(&session_id, "REST cancellation requested")
        .await
    {
        CancelRunResult::Cancelling => super::http_error::json_response(
            StatusCode::ACCEPTED,
            &serde_json::json!({ "status": "cancelling", "session_id": session_id }),
        ),
        CancelRunResult::NotFound => super::http_error::error_response(
            StatusCode::NOT_FOUND,
            nonoclaw_core::AppError::new(
                nonoclaw_core::ErrorCode::NotFound,
                "no active run exists for this session",
                false,
                "rest_cancel_run",
            ),
        ),
        CancelRunResult::NotCancellable => super::http_error::error_response(
            StatusCode::CONFLICT,
            nonoclaw_core::AppError::new(
                nonoclaw_core::ErrorCode::InvalidRequest,
                "the session is performing non-cancellable exclusive work",
                true,
                "rest_cancel_run",
            ),
        ),
        CancelRunResult::TimedOut => super::http_error::error_response(
            StatusCode::GATEWAY_TIMEOUT,
            nonoclaw_core::AppError::new(
                nonoclaw_core::ErrorCode::Internal,
                "cancellation did not complete in time",
                true,
                "rest_cancel_run",
            ),
        ),
    }
}

/// Programmatic entry for the in-process AutoDream scheduler: same path as
/// `POST /api/run` but without axum extraction or auth (the caller is the
/// server itself). Returns the NDJSON streaming response.
pub async fn run_handler_for_dream(
    state: Arc<AppState>,
    req: RunRequest,
    expected_project_generation: u64,
) -> Result<Response, String> {
    Ok(run_handler_inner(state, req, Some(expected_project_generation)).await)
}

async fn run_handler_inner(
    state: Arc<AppState>,
    mut req: RunRequest,
    expected_project_generation: Option<u64>,
) -> Response {
    let project_transition = state.projects.lock_transition().await;
    let project = state.project();
    if expected_project_generation.is_some_and(|generation| generation != project.generation()) {
        return super::http_error::error_response(
            StatusCode::CONFLICT,
            nonoclaw_core::AppError::new(
                nonoclaw_core::ErrorCode::InvalidRequest,
                "the project changed before the run could start",
                true,
                "rest_run_project_generation",
            ),
        );
    }
    // The scheduler's idle check is advisory; repeat the global run gate while
    // holding the same transition mutex used by every run startup. This makes
    // "no active foreground run at dream start" atomic with lease acquisition.
    if req.dream && state.session_hub.has_active_runs().await {
        return super::http_error::error_response(
            StatusCode::CONFLICT,
            nonoclaw_core::AppError::new(
                nonoclaw_core::ErrorCode::InvalidRequest,
                "foreground work became active before the dream could start",
                true,
                "dream_run_gate",
            ),
        );
    }
    // Only external REST runs count as user activity. AutoDream must not reset
    // the idle timer that triggered it.
    if !req.dream {
        *state.last_activity.lock().await = std::time::SystemTime::now();
    }
    // Resolve or create a session.
    let session_handle = if let Some(ref id) = req.session_id {
        match resume_session(&state.session_service, project.cwd(), id) {
            Ok(handle) => handle,
            Err(e) => {
                return super::http_error::error_response(
                    StatusCode::NOT_FOUND,
                    nonoclaw_core::AppError::new(
                        nonoclaw_core::ErrorCode::NotFound,
                        format!("session could not be resumed: {e}"),
                        false,
                        "rest_run_session",
                    ),
                );
            }
        }
    } else {
        match create_new_session(&state.session_service, project.cwd(), project.config()) {
            Some(handle) => handle,
            None => {
                return super::http_error::error_response(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    nonoclaw_core::AppError::new(
                        nonoclaw_core::ErrorCode::Storage,
                        "session storage is unavailable",
                        true,
                        "rest_run_session_create",
                    ),
                );
            }
        }
    };

    let session = session_handle.session.clone();
    let session_id = session.id().to_string();
    // The dream prompt is assembled before the session exists; inject the real
    // ID now so its phase-1 `ls -t` instruction names (and skips) the live
    // transcript it is about to write.
    if req.dream {
        req.prompt = super::dream::inject_own_session_id(&req.prompt, &session_id);
    }
    let mut run_lease = match state.session_hub.try_acquire_run(&session_id, None).await {
        Ok(lease) => lease,
        Err(()) => {
            return super::http_error::error_response(
                StatusCode::CONFLICT,
                nonoclaw_core::AppError::new(
                    nonoclaw_core::ErrorCode::InvalidRequest,
                    "this session already has an active run",
                    true,
                    "rest_run_lease",
                ),
            )
        }
    };
    run_lease.set_description(req.prompt.clone()).await;
    // Tag freshly created dream sessions so auto-resume skips them.
    if req.dream && req.session_id.is_none() {
        if let Err(e) = session
            .write_tag(nonoclaw_engine::session::DREAM_SESSION_TAG)
            .await
        {
            tracing::warn!(error = %e, "failed to tag dream session");
        }
    }
    let session_snapshot = match session.snapshot().await {
        Ok(s) => s,
        Err(_) => {
            run_lease.finish().await;
            return super::http_error::error_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                nonoclaw_core::AppError::new(
                    nonoclaw_core::ErrorCode::Storage,
                    "session snapshot is unavailable",
                    true,
                    "rest_run_snapshot",
                ),
            );
        }
    };

    // Resolve model.
    let model_used = if let Some(m) = req.model.clone() {
        m
    } else {
        state.active_model.lock().await.clone()
    };

    // Resolve permission mode.
    let perm_mode = match req
        .permission_mode
        .as_deref()
        .and_then(PermissionMode::from_kebab)
    {
        Some(mode) => mode,
        None => *state.permission_mode.lock().await,
    };

    // Build engine options via the same canonical path as WebSocket runs.
    let mut options = project
        .config()
        .resolve_run(RunConfigOverrides {
            source: ConfigSource::WebRequest {
                field: "rest_run".into(),
            },
            model: Some(model_used.clone()),
            max_turns: req.max_turns,
            permission_mode: Some(perm_mode),
            append_system_prompt: req.append_system_prompt.clone(),
            arguments: req.arguments.clone(),
            reasoning_effort: req.reasoning_effort.clone(),
            is_non_interactive: true,
            ..Default::default()
        })
        .options;

    // REST runs have no interactive resolver — auto-deny permissions and
    // auto-answer questions with "no response" if the mode requires interaction.
    // In `auto` or `bypassPermissions` mode, the permission resolver is never
    // called, so this is just a safety net.
    let pending_perms = Arc::clone(&state.pending_permissions);
    let perm_meta = Arc::clone(&state.permission_meta);
    let permission_session_id = session_id.clone();
    // Mirrors localHistoryRedaction: opt-out keeps REST permission records
    // plaintext, matching the WS path (run_handler::make_permission_resolver).
    let permission_redact = super::connection::history_redaction_enabled(project.config());
    options.permission_resolver = Some(Arc::new(move |request| {
        let pending_perms = Arc::clone(&pending_perms);
        let perm_meta = Arc::clone(&perm_meta);
        let session_id = permission_session_id.clone();
        Box::pin(async move {
            let message = if permission_redact {
                nonoclaw_core::redact_text(&request.message)
            } else {
                request.message.clone()
            };
            let input = if permission_redact {
                nonoclaw_core::redact_value(request.input.clone())
            } else {
                request.input.clone()
            };
            let (sender, receiver) = tokio::sync::oneshot::channel();
            let request_id = uuid::Uuid::new_v4().to_string();
            let key = (session_id.clone(), request_id.clone());
            pending_perms.lock().await.insert(key.clone(), sender);
            perm_meta.lock().await.insert(
                key,
                super::permission_api::PendingPermissionInfo {
                    session_id,
                    request_id,
                    tool_name: request.tool_name,
                    message,
                    input,
                },
            );
            receiver
                .await
                .unwrap_or_else(|_| PermissionDecision::deny("auto-denied in REST mode"))
        })
    }));
    options.is_non_interactive = true;
    options.skills_manager = Some(Arc::clone(project.skills_manager()));
    options.background_registry = Some(Arc::clone(&state.background_registry));

    // Build the client.
    let run_client = match project
        .config()
        .client_for(ClientPurpose::Conversation, Some(&model_used))
    {
        Ok(client) => client,
        Err(err) => {
            tracing::warn!(model = %model_used, error = %err, "rest run client build failed");
            run_lease.finish().await;
            return super::http_error::error_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                super::http_error::model_client_error(
                    project.config(),
                    &model_used,
                    &err,
                    "rest_run_client",
                ),
            );
        }
    };

    let engine = QueryEngine::with_session(
        run_client,
        Arc::clone(&state.registry),
        Arc::clone(&state.todos),
        options,
        session.clone(),
        session_snapshot,
    );

    let controller = RunController::new(
        engine
            .run_context(project.cwd().to_path_buf())
            .with_transport_redaction(super::connection::history_redaction_enabled(
                project.config(),
            )),
    );
    if run_lease.set_controller(controller.clone()).await.is_err() {
        run_lease.finish().await;
        return super::http_error::error_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            nonoclaw_core::AppError::new(
                nonoclaw_core::ErrorCode::Internal,
                "the reserved run slot was lost",
                true,
                "rest_run_lease",
            ),
        );
    }
    drop(project_transition);

    // Channel for streaming events back to the HTTP response.
    let (event_tx, event_rx) = mpsc::unbounded_channel::<RunStreamItem>();

    // Spawn the engine run in a background task.
    let session_for_run = session.clone();
    let state_for_run = Arc::clone(&state);
    // Label-free reward signals: per-run tool success/failure counts, observed
    // from the event stream (no LLM judge involved).
    let tool_stats = Arc::new(std::sync::atomic::AtomicU64::new(0)); // high 32: ok, low 32: fail
    let tool_stats_consumer = Arc::clone(&tool_stats);
    tokio::spawn(async move {
        let session_for_events = session_for_run.clone();
        let event_tx_done = event_tx.clone();
        let completion = controller
            .start(
                engine,
                MessageContent::from_text(&req.prompt),
                move |sequenced| {
                    let session_clone = session_for_events.clone();
                    let tx = event_tx.clone();
                    let stats = Arc::clone(&tool_stats_consumer);
                    async move {
                        if let nonoclaw_core::RunEvent::ToolExecutionFinished { status, .. } =
                            &sequenced.event
                        {
                            use nonoclaw_core::TechnicalStatus;
                            let shift = match status {
                                TechnicalStatus::Succeeded | TechnicalStatus::Repaired => 32,
                                TechnicalStatus::Failed => 0,
                                _ => {
                                    let revision = session_clone
                                        .snapshot()
                                        .await
                                        .map(|s| s.revision)
                                        .unwrap_or_default();
                                    let envelope = sequenced.with_session_revision(revision);
                                    let _ = tx.send(RunStreamItem::Event { envelope });
                                    return;
                                }
                            };
                            stats.fetch_add(1u64 << shift, std::sync::atomic::Ordering::Relaxed);
                        }
                        let revision = session_clone
                            .snapshot()
                            .await
                            .map(|s| s.revision)
                            .unwrap_or_default();
                        let envelope = sequenced.with_session_revision(revision);
                        let _ = tx.send(RunStreamItem::Event { envelope });
                    }
                },
            )
            .wait()
            .await;

        let terminal = completion.terminal;
        let revision = session_for_run
            .snapshot()
            .await
            .map(|s| s.revision)
            .unwrap_or_default();

        // Level-1 RL label: persist the terminal outcome + heuristic reward.
        {
            let (status, detail, turns) = match (&terminal.status, &terminal.reason) {
                (RunTerminalStatus::Done, reason) => {
                    let turns = terminal.result.as_ref().map(|r| r.turns).unwrap_or(0);
                    let detail = match reason {
                        nonoclaw_engine::RunFinishReason::Completed { detail } => detail.clone(),
                        other => format!("{other:?}"),
                    };
                    ("done", detail, turns)
                }
                (RunTerminalStatus::Cancelled, reason) => {
                    let detail = match reason {
                        nonoclaw_engine::RunFinishReason::Cancelled { reason } => reason.clone(),
                        other => format!("{other:?}"),
                    };
                    ("cancelled", detail, 0)
                }
                (RunTerminalStatus::Error, reason) => {
                    let detail = match reason {
                        nonoclaw_engine::RunFinishReason::Error { message, .. } => {
                            nonoclaw_core::redact_text(message)
                        }
                        other => format!("{other:?}"),
                    };
                    ("error", detail, 0)
                }
            };
            let packed = tool_stats.load(std::sync::atomic::Ordering::Relaxed);
            let signals = nonoclaw_engine::session::RewardSignals {
                tools_ok: (packed >> 32) as u32,
                tools_failed: packed as u32,
            };
            let (reward, detail) =
                nonoclaw_engine::jev_reward::run_reward_with_jev(status, &detail, turns, &signals)
                    .await;
            if let Err(e) = session_for_run
                .write_run_outcome(
                    &terminal.run_id,
                    status,
                    reward,
                    turns,
                    &detail,
                    &terminal.usage(),
                    terminal.api_format().label(),
                )
                .await
            {
                tracing::warn!(error = %e, "failed to persist run outcome");
            }
        }

        match terminal.status {
            RunTerminalStatus::Done => {
                if let Some(r) = terminal.result {
                    state_for_run
                        .session_hub
                        .accumulate_usage(&session_id, &r.usage, r.api_format)
                        .await;
                    let finish = match &terminal.reason {
                        nonoclaw_engine::RunFinishReason::Completed { .. } => "completed",
                        nonoclaw_engine::RunFinishReason::MaxTurns { .. } => "max_turns",
                        nonoclaw_engine::RunFinishReason::BudgetExceeded { .. } => {
                            "budget_exceeded"
                        }
                        nonoclaw_engine::RunFinishReason::ContextLimit { .. } => "context_limit",
                        _ => "other",
                    }
                    .to_string();
                    let _ = event_tx_done.send(RunStreamItem::Done {
                        run_id: terminal.run_id.clone(),
                        session_id: session_id.clone(),
                        session_revision: revision,
                        text: r.text,
                        usage: serde_json::to_value(
                            nonoclaw_api::normalize_usage_to_anthropic_shape(
                                &r.usage,
                                r.api_format,
                            ),
                        )
                        .unwrap_or_default(),
                        turns: r.turns,
                        stop_reason: r.stop_reason.as_ref().map(|s| s.as_str().to_string()),
                        finish,
                    });
                } else {
                    let _ = event_tx_done.send(RunStreamItem::Error {
                        run_id: terminal.run_id.clone(),
                        session_id: session_id.clone(),
                        message: "run completed without a result".into(),
                        retryable: false,
                    });
                }
            }
            RunTerminalStatus::Cancelled => {
                let _ = event_tx_done.send(RunStreamItem::Error {
                    run_id: terminal.run_id.clone(),
                    session_id: session_id.clone(),
                    message: "run cancelled".into(),
                    retryable: false,
                });
            }
            RunTerminalStatus::Error => {
                let reason = match &terminal.reason {
                    nonoclaw_engine::RunFinishReason::Error {
                        message, retryable, ..
                    } => (nonoclaw_core::redact_text(message), *retryable),
                    other => (format!("{other:?}"), false),
                };
                let _ = event_tx_done.send(RunStreamItem::Error {
                    run_id: terminal.run_id.clone(),
                    session_id: session_id.clone(),
                    message: reason.0,
                    retryable: reason.1,
                });
            }
        }
        run_lease.finish().await;
    });

    // Convert the mpsc receiver into an NDJSON stream using futures::stream.
    let stream = futures::stream::unfold(event_rx, |mut rx| async move {
        rx.recv().await.map(|item| {
            let line = serde_json::to_string(&item).unwrap_or_default();
            (Ok::<_, std::convert::Infallible>(format!("{line}\n")), rx)
        })
    });

    Response::builder()
        .status(StatusCode::OK)
        .header("content-type", "application/x-ndjson")
        .header("cache-control", "no-store")
        .body(Body::from_stream(stream))
        .unwrap()
}
