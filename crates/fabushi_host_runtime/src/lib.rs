//! Mahayana Host/Runner ownership boundary matching Grok Bot 0.18.
//!
//! Coordinator supervision lives in `source/node-agent-coordinator`; this
//! crate owns accepted turn execution, stream attempts, retry/checkpoint policy,
//! cancellation and terminal settlement.

pub mod extensions;
pub mod cursor_backend;
pub mod host_paths;
pub mod gateway_config;
pub mod gateway_command_error;
pub mod gateway_protocol;
pub mod gateway_server;
pub mod host_event_bus;
pub mod runner;
pub use runner::{
    AttemptCheckpoint, AttemptProgress, CheckpointBoundary, CompletedAwaitOutcome,
    ContextWindowTracker, FullStreamSanitizer, HIDDEN_PROMPT_MARKER, MAX_SAFE_TOKEN_COUNT,
    ModelResolutionTicket, RecentUserMessage, ResolvedModelTracker, RetryDecision,
    SUMMARIZATION_MAX_OUTPUT_TOKENS, SUMMARIZATION_MAX_PROMPT_CHARS, SanitizedExtendedUsage,
    SanitizedUsage, StreamAttemptPolicy, StreamFailureKind, StreamSanitizerItem, StreamWatchdog,
    SummarizationPolicy, TOOL_CALL_IDENTITY_CAP, TerminalOutcome, ToolCallIdentity,
    ToolSurfaceUpdate, TransientStreamError, TurnCancellation, TurnEndedUsage, TurnOwnerToken,
    TurnRunFinished, TurnRunOptions, TurnRunShell, TurnRunShellError, TurnRunStarted,
    TurnSettlement, TurnUsage, add_token_counts, await_block_until_ms,
    build_unanswered_questions_note, classify_completed_await_outcome, merge_turn_usage,
    sanitize_usage, select_unconfirmed_user_messages, should_use_self_summary,
    summarization_policy, to_safe_token_count, to_safe_usage_count, total_input_tokens,
    turn_usage_from_turn_ended,
};

pub mod sand_activity;
pub mod sha256;
pub mod storage;
pub mod host_diagnostics;
pub mod host_invariant;
pub mod r#box;
pub mod automations;
pub mod workflows;
pub mod watched_directory;
pub mod groups;
pub mod attachment_paths;
pub mod media_mime;
pub mod media_understanding_defaults;
pub mod ports;
pub mod durable_file_policy;
pub mod sand_user_identity;
pub mod agents;
pub mod transcript_mutation_events;
pub mod selected_image_inputs;
pub mod host_request_context;
pub mod agent_isolation;
pub mod host_secret_store;
pub mod transcript_mirror;

pub mod cloud_agents;

pub mod connectors;
pub mod send_trace_host;

pub mod sand_multitask;

pub mod device_pairing_owner;
pub use device_pairing_owner::DevicePairingOwner;

pub mod host_gateway_api;
pub mod error_diagnostics;
pub mod process_spawn_diagnostics;
