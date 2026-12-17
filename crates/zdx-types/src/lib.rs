//! Pure, shared ZDX value types (DTOs/enums) with no runtime dependencies.
//!
//! This crate contains plain data shapes used across providers, tools,
//! agent events, and thread persistence. It must not take local crate
//! dependencies and must not contain I/O, HTTP, config loading, or
//! runtime service wiring.

pub mod events;
pub mod images;
pub mod logging;
pub mod messages;
pub mod prompt_bytes;
pub mod providers;
pub mod tool_view;
pub mod tools;

pub use events::{
    AgentEvent, ErrorKind, ImageContent, NoticeKind, ToolError, ToolOutput, TurnStatus,
};
pub use messages::{
    ChatContentBlock, ChatMessage, ContentBlockType, IdOrigin, ImagePosition, MessageContent,
    ReasoningBlock, ReasoningReplay, ReplayToken, STEER_PHASE, SignatureProvider,
    current_turn_start, cut_earlier_thinking_replay, estimated_input_tokens,
    strip_voice_transcript, wrap_voice_transcript,
};
pub use prompt_bytes::{HelperPart, PromptAssembly, PromptBytes, fill_helper_template};
pub use providers::{
    InputTransformations, ProviderError, ProviderErrorKind, ProviderResult, ProviderStream,
    ReasoningRemovals, RequestPointer, StreamEvent, Usage,
};
pub use tool_view::{ToolView, ViewLimits, tool_output_view, tool_view};
pub use tools::{
    ToolDefinition, ToolResult, ToolResultBlock, ToolResultContent, tool_command_text, tool_ref,
    tool_summary_text,
};
pub mod config;
pub use config::{TextVerbosity, ThinkingLevel};
pub use images::sniff_raster_image_mime;
pub use logging::log_field;
