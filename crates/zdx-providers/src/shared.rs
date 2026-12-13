//! Provider-agnostic shared helpers. Pure value types live in `zdx_types`.

use std::time::Duration;

use anyhow::{Context, Result};
use eventsource_stream::EventStreamError;
use reqwest::header::HeaderValue;
use serde_json::Value;
pub use zdx_types::providers::{UsageDelta, merge_cache_read_reported};
pub use zdx_types::{
    ChatContentBlock, ChatMessage, ContentBlockType, IdOrigin, MessageContent, ProviderError,
    ProviderErrorKind, ProviderResult, ProviderStream, ReasoningBlock, ReplayToken,
    SignatureProvider, StreamEvent, Usage, strip_voice_transcript, wrap_voice_transcript,
};

/// Standard User-Agent header for zdx API requests.
///
/// Used by all API-key providers for identification. OAuth providers
/// use mimicked User-Agents for compatibility.
pub const USER_AGENT: &str = concat!("zdx/", env!("CARGO_PKG_VERSION"));

/// Connect ceiling for streaming model requests.
const STREAM_CONNECT_TIMEOUT: Duration = Duration::from_secs(30);
/// Per-read ceiling for streaming model requests, reset by every byte that
/// arrives (keepalive pings included). A backstop for a socket that goes
/// silent, also when the engine's no-progress limit is disabled; it sits
/// above that limit's 5-minute default so the clearer stall error fires first. There is deliberately no total timeout:
/// healthy streams can run longer than any fixed bound.
const STREAM_READ_TIMEOUT: Duration = Duration::from_mins(20);

/// HTTP client for streaming model requests, with connect and per-read
/// timeouts but no total request timeout.
#[must_use]
pub fn streaming_http_client() -> reqwest::Client {
    build_streaming_http_client(STREAM_CONNECT_TIMEOUT, STREAM_READ_TIMEOUT)
}

fn build_streaming_http_client(connect: Duration, read: Duration) -> reqwest::Client {
    reqwest::Client::builder()
        .connect_timeout(connect)
        .read_timeout(read)
        .build()
        .expect("TLS backend must initialize, as for reqwest::Client::new")
}

/// Parses a string into an HTTP header value, returning a contextual error
/// instead of silently substituting an empty value when the input contains
/// bytes that are invalid in an HTTP header (e.g. a stray newline or control
/// character in an API key or token). The error never includes the value.
///
/// # Errors
/// Returns an error if `value` is not a valid HTTP header value.
pub(crate) fn header_value(label: &str, value: &str) -> Result<HeaderValue> {
    HeaderValue::from_str(value)
        .with_context(|| format!("{label} is not a valid HTTP header value"))
}

// ============================================================================
// Config resolution helpers
// ============================================================================

/// Resolves an API key with precedence: config > env.
///
/// # Errors
/// Returns an error if no key is available in config or env.
pub fn resolve_api_key(
    config_api_key: Option<&str>,
    env_var: &str,
    config_section: &str,
) -> Result<String> {
    if let Some(key) = config_api_key {
        let trimmed = key.trim();
        if !trimmed.is_empty() {
            return Ok(trimmed.to_string());
        }
    }

    std::env::var(env_var).context(format!(
        "No API key available. Set {env_var} or api_key in [providers.{config_section}]."
    ))
}

/// Resolves a base URL with precedence: env > config > default.
///
/// # Errors
/// Returns an error if the configured URL is not parseable.
pub fn resolve_base_url(
    config_base_url: Option<&str>,
    env_var: &str,
    default_url: &str,
    provider_name: &str,
) -> Result<String> {
    if let Ok(env_url) = std::env::var(env_var) {
        let trimmed = env_url.trim();
        if !trimmed.is_empty() {
            validate_url(trimmed, provider_name)?;
            return Ok(trimmed.to_string());
        }
    }

    if let Some(config_url) = config_base_url {
        let trimmed = config_url.trim();
        if !trimmed.is_empty() {
            validate_url(trimmed, provider_name)?;
            return Ok(trimmed.to_string());
        }
    }

    Ok(default_url.to_string())
}

/// Validates that a URL is well-formed.
fn validate_url(url: &str, provider_name: &str) -> Result<()> {
    url::Url::parse(url).with_context(|| format!("Invalid {provider_name} base URL: {url}"))?;
    Ok(())
}

/// Normalizes the provided system prompt.
///
/// Returns `None` when the prompt is absent or whitespace-only.
pub fn merge_system_prompt(system: Option<&str>) -> Option<String> {
    system
        .map(str::trim)
        .filter(|prompt| !prompt.is_empty())
        .map(ToOwned::to_owned)
}

/// Extracts a user-visible provider error message from a JSON error payload.
///
/// Falls back to a compact serialized payload when the provider omits a
/// top-level string message.
#[must_use]
pub fn error_message_from_payload(error: &Value, message_keys: &[&str]) -> String {
    for key in message_keys {
        if let Some(message) = error.get(key).and_then(Value::as_str) {
            let trimmed = message.trim();
            if !trimmed.is_empty() {
                return trimmed.to_string();
            }
        }
    }

    let raw = serde_json::to_string(error).unwrap_or_else(|_| format!("{error:?}"));
    let compact = if raw.len() > 1200 {
        format!("{}…", &raw[..raw.floor_char_boundary(1200)])
    } else {
        raw
    };
    format!("Upstream error payload: {compact}")
}

/// Maps an `EventStreamError` from the `eventsource-stream` SSE parser into a
/// `ProviderError`, distinguishing transport-level failures (retryable) from
/// SSE framing/UTF-8 parser failures (non-retryable).
///
/// Transport failures (socket reset, connection dropped, etc.) are classified
/// as `ProviderErrorKind::Transport`, so the engine's transparent retry loop
/// can recover before any visible output. UTF-8 / SSE-parser errors stay as
/// `ProviderErrorKind::Parse` and remain non-retryable, matching the contract
/// that real protocol/decoding bugs should surface as fatal turn failures.
pub fn map_event_stream_error<E>(err: EventStreamError<E>) -> ProviderError
where
    E: std::fmt::Display,
{
    match err {
        EventStreamError::Transport(e) => {
            ProviderError::transport(format!("SSE stream network error: {e}"))
        }
        EventStreamError::Utf8(e) => ProviderError::new(
            ProviderErrorKind::Parse,
            format!("SSE stream UTF-8 error: {e}"),
        ),
        EventStreamError::Parser(e) => ProviderError::new(
            ProviderErrorKind::Parse,
            format!("SSE stream parse error: {e}"),
        ),
    }
}

/// Classifies a `reqwest` failure using its typed error category.
pub fn classify_reqwest_error(err: &reqwest::Error) -> ProviderError {
    if err.is_builder() || err.is_redirect() || err.is_decode() {
        ProviderError::request(format!("Request error: {err}"))
    } else if err.is_timeout() {
        ProviderError::timeout(format!("Request timed out: {err}"))
    } else if let Some(status) = err.status() {
        ProviderError::http_status(status.as_u16(), "")
    } else {
        ProviderError::transport(format!("Request transport error: {err}"))
    }
}

// ============================================================================
// Request logging
// ============================================================================

/// Host + path of a URL, for logging. Deliberately drops the scheme, any
/// userinfo, and the query string so a credential in a configured base URL
/// (or an API key passed as a query parameter) can never reach the log.
fn endpoint_label(url: &str) -> String {
    reqwest::Url::parse(url).map_or_else(
        |_| "-".to_string(),
        |parsed| format!("{}{}", parsed.host_str().unwrap_or("-"), parsed.path()),
    )
}

/// Log an outbound provider request. Records only the client label and
/// host+path — never headers, bodies, or credentials.
///
/// `client` is the request implementation (`anthropic`, `claude-cli`,
/// `chat-completions`, …), which the engine's `turn` span does not express.
/// The model is deliberately omitted: the engine span already carries it, and
/// repeating it on every line makes the monitor's Logs tab harder to read.
pub(crate) fn log_request(client: &str, url: &str) {
    tracing::debug!(client, endpoint = %endpoint_label(url), "Provider request sent");
}

/// Validate a provider response status, logging the outcome and converting a
/// non-success into a `ProviderError` carrying the (untruncated) body.
///
/// # Errors
/// Returns a `ProviderError` when the response status is not a success.
pub(crate) async fn check_response_status(
    client: &str,
    response: reqwest::Response,
) -> Result<reqwest::Response> {
    let status = response.status();
    if status.is_success() {
        tracing::debug!(
            client,
            status = status.as_u16(),
            "Provider accepted request"
        );
        return Ok(response);
    }
    let error_body = response.text().await.unwrap_or_default();
    tracing::warn!(
        client,
        status = status.as_u16(),
        error = %zdx_types::log_field(&error_body, 300),
        "Provider request failed"
    );
    Err(ProviderError::http_status(status.as_u16(), &error_body).into())
}

/// Extracts text and an optional image from tool result content.
///
/// Returns the text output and `Some((mime_type, base64_data))` when the
/// result carries an image block.
pub(crate) fn extract_tool_result_with_image(
    content: &zdx_types::ToolResultContent,
) -> (String, Option<(String, String)>) {
    match content {
        zdx_types::ToolResultContent::Text(text) => (text.clone(), None),
        zdx_types::ToolResultContent::Blocks(blocks) => {
            let text = blocks
                .iter()
                .find_map(|block| match block {
                    zdx_types::ToolResultBlock::Text { text } => Some(text.clone()),
                    zdx_types::ToolResultBlock::Image { .. } => None,
                })
                .unwrap_or_default();

            let image = blocks.iter().find_map(|block| match block {
                zdx_types::ToolResultBlock::Image { mime_type, data } => {
                    Some((mime_type.clone(), data.clone()))
                }
                zdx_types::ToolResultBlock::Text { .. } => None,
            });

            (text, image)
        }
    }
}

#[cfg(test)]
mod request_log_tests {
    use super::endpoint_label;

    #[test]
    fn endpoint_label_drops_credentials_and_query() {
        assert_eq!(
            endpoint_label("https://api.openai.com/v1/responses"),
            "api.openai.com/v1/responses"
        );
        // Query strings can carry API keys; userinfo can carry passwords.
        assert_eq!(
            endpoint_label(
                "https://generativelanguage.googleapis.com/v1beta/models/x:stream?key=SECRET"
            ),
            "generativelanguage.googleapis.com/v1beta/models/x:stream"
        );
        assert_eq!(
            endpoint_label("https://user:pass@proxy.internal/v1/chat/completions"),
            "proxy.internal/v1/chat/completions"
        );
        assert_eq!(endpoint_label("not a url"), "-");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A socket that delivers the headers and one chunk, then goes silent,
    /// must end in a retryable error once the per-read timeout elapses, not
    /// hang. A total request timeout would also stop it, but would cut off
    /// healthy long streams, so this pins the per-read backstop instead.
    #[tokio::test]
    async fn streaming_client_read_timeout_ends_a_silent_body() {
        use eventsource_stream::Eventsource as _;
        use futures_util::StreamExt as _;
        use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut buf = [0u8; 4096];
            let _ = socket.read(&mut buf).await.unwrap();
            socket
                .write_all(
                    b"HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\n\
                      transfer-encoding: chunked\r\n\r\n\
                      16\r\nevent: ping\ndata: {}\n\n\r\n",
                )
                .await
                .unwrap();
            // Hold the connection open without writing anything else.
            tokio::time::sleep(Duration::from_secs(30)).await;
            drop(socket);
        });

        let client =
            build_streaming_http_client(Duration::from_secs(5), Duration::from_millis(300));
        let response = client
            .get(format!("http://{address}/v1/messages"))
            .send()
            .await
            .unwrap();
        // Same shape as the providers: SSE parsed over the byte stream.
        let mut events = response.bytes_stream().eventsource();
        let first = events.next().await.unwrap().unwrap();
        assert_eq!(first.event, "ping");

        let started = std::time::Instant::now();
        let err = tokio::time::timeout(Duration::from_secs(5), events.next())
            .await
            .expect("silent body must not hang past the read timeout")
            .expect("stream should yield an error, not end")
            .unwrap_err();
        assert!(started.elapsed() >= Duration::from_millis(250));
        let EventStreamError::Transport(raw) = &err else {
            panic!("expected a transport error: {err:?}");
        };
        assert!(raw.is_timeout(), "expected a read timeout: {raw:?}");
        assert!(map_event_stream_error(err).is_retryable());
        server.abort();
    }

    #[test]
    fn test_merge_system_prompt_passthrough() {
        assert_eq!(merge_system_prompt(None), None);
        assert_eq!(merge_system_prompt(Some("   ")), None);
        assert_eq!(
            merge_system_prompt(Some("  hello world  ")),
            Some("hello world".to_string())
        );
    }

    #[test]
    fn test_map_event_stream_error_transport_is_retryable() {
        let io_err = std::io::Error::new(std::io::ErrorKind::ConnectionReset, "broken pipe");
        let err: EventStreamError<std::io::Error> = EventStreamError::Transport(io_err);
        let mapped = map_event_stream_error(err);

        assert_eq!(mapped.kind, ProviderErrorKind::Transport);
        assert!(mapped.message.contains("network error"));
        assert!(
            mapped.is_retryable(),
            "transport-level SSE failures must be retryable, got {mapped:?}",
        );
    }

    #[test]
    fn test_map_event_stream_error_utf8_is_not_retryable() {
        let utf8_err = String::from_utf8(vec![0xF0, 0x9F]).unwrap_err();
        let err: EventStreamError<std::io::Error> = EventStreamError::Utf8(utf8_err);
        let mapped = map_event_stream_error(err);

        assert_eq!(mapped.kind, ProviderErrorKind::Parse);
        assert!(
            !mapped.is_retryable(),
            "UTF-8 framing errors must stay non-retryable, got {mapped:?}",
        );
    }

    #[tokio::test]
    async fn test_classify_reqwest_send_error_is_transport() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            drop(stream);
        });

        let raw = reqwest::Client::new()
            .post(format!("http://{address}"))
            .body("request body")
            .send()
            .await
            .unwrap_err();
        server.await.unwrap();

        assert!(raw.is_request(), "expected reqwest request error: {raw:?}");
        assert!(raw.to_string().contains("error sending request"));
        let mapped = classify_reqwest_error(&raw);
        assert_eq!(mapped.kind, ProviderErrorKind::Transport);
        assert!(mapped.is_retryable());
    }

    #[tokio::test]
    async fn test_classify_reqwest_builder_error_is_not_retryable() {
        let raw = reqwest::Client::new()
            .get("http://[::1")
            .send()
            .await
            .unwrap_err();

        assert!(raw.is_builder(), "expected reqwest builder error: {raw:?}");
        let mapped = classify_reqwest_error(&raw);
        assert_eq!(mapped.kind, ProviderErrorKind::Request);
        assert!(!mapped.is_retryable());
    }
}
