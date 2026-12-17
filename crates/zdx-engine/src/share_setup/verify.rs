//! Live checks of a deployed share Worker. The admin token goes only to the
//! address setup's own deploy reported (the custom domain in the user's zone,
//! or the account's workers.dev address), over HTTPS with certificate checks,
//! and only right after that address answered, without the token, as a zdx
//! share Worker: `robots.txt`, the unknown-link page, and the admin API's
//! refusal all match what `apps/share/src/index.ts` sends. That is the origin
//! the gateway sends the token to on every call. Redirects are never
//! followed.

use std::time::Duration;

use anyhow::{Context, Result};

use super::AdminToken;

const REQUEST_TIMEOUT: Duration = Duration::from_secs(20);
const MAX_BODY: usize = 64 * 1024;
const ROBOTS: &str = "User-agent: *\nDisallow: /\n";
/// A well-formed link token that is never issued (43 base64url characters).
const UNKNOWN_LINK: &str = "/s/AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA";
/// The link state of an artifact ref no path hashes to (all zeros): a small
/// answer however many links exist.
const ADMIN_STATUS: &str =
    "/api/v1/artifacts/0000000000000000000000000000000000000000000000000000000000000000/share";

/// The HTTP client the checks use.
pub struct Checks {
    client: reqwest::Client,
    connect_origin: Option<String>,
    pub(crate) poll: Duration,
}

impl Checks {
    /// # Errors
    /// Returns an error when the HTTP client cannot be built.
    pub fn new() -> Result<Self> {
        Ok(Self {
            client: client()?,
            connect_origin: None,
            poll: Duration::from_secs(5),
        })
    }

    /// Tests: every request goes to `origin` (a local fake Worker) instead of
    /// the address's own host, polling every `poll`.
    ///
    /// # Errors
    /// Returns an error when the HTTP client cannot be built.
    pub fn connecting_to(origin: &str, poll: Duration) -> Result<Self> {
        Ok(Self {
            client: client()?,
            connect_origin: Some(origin.trim_end_matches('/').to_string()),
            poll,
        })
    }

    async fn get(
        &self,
        base: &str,
        path: &str,
        token: Option<&AdminToken>,
    ) -> Result<Answer, String> {
        let origin = self.connect_origin.as_deref().unwrap_or(base);
        let mut request = self.client.get(format!("{origin}{path}"));
        if let Some(token) = token {
            request = request.bearer_auth(token.expose());
        }
        let mut response = request.send().await.map_err(|error| describe(&error))?;
        let status = response.status().as_u16();
        let header = |name: &str| {
            response
                .headers()
                .get(name)
                .and_then(|value| value.to_str().ok())
                .unwrap_or_default()
                .to_ascii_lowercase()
        };
        let cache_control = header("cache-control");
        let robots_tag = header("x-robots-tag");
        let mut body = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(|error| describe(&error))? {
            if body.len() + chunk.len() > MAX_BODY {
                return Err(format!("{path} answered more than {MAX_BODY} bytes"));
            }
            body.extend_from_slice(&chunk);
        }
        Ok(Answer {
            status,
            cache_control,
            robots_tag,
            body,
        })
    }

    /// Whether `base` serves a zdx share Worker, and whether its admin token
    /// is set. Sends no secret. `Err` says what did not match.
    pub(crate) async fn fingerprint(&self, base: &str) -> Result<AdminTokenState, String> {
        let robots = self.get(base, "/robots.txt", None).await?;
        if robots.status != 200
            || robots.body != ROBOTS.as_bytes()
            || !robots.cache_control.contains("no-store")
        {
            return Err(format!(
                "/robots.txt answered {} without the share Worker's rules",
                robots.status
            ));
        }
        let link = self.get(base, UNKNOWN_LINK, None).await?;
        if link.status != 404
            || !link.cache_control.contains("no-store")
            || !link.robots_tag.contains("noindex")
        {
            return Err(format!(
                "an unknown link answered {} instead of the share Worker's private 404",
                link.status
            ));
        }
        let admin = self.get(base, ADMIN_STATUS, None).await?;
        match (admin.status, admin.error_code().as_deref()) {
            (401, Some("unauthorized")) => Ok(AdminTokenState::Set),
            (503, Some("not_configured")) => Ok(AdminTokenState::Missing),
            (status, _) => Err(format!(
                "the admin API answered {status} without a token, not the share Worker's refusal"
            )),
        }
    }

    /// Whether the Worker takes `token`. Call only right after
    /// [`Self::fingerprint`] passed for the same `base`.
    pub(crate) async fn authorized(
        &self,
        base: &str,
        token: &AdminToken,
    ) -> Result<TokenCheck, String> {
        let answer = self.get(base, ADMIN_STATUS, Some(token)).await?;
        match answer.status {
            200 => {
                let status = serde_json::from_slice::<serde_json::Value>(&answer.body)
                    .ok()
                    .is_some_and(|value| {
                        value.get("share").is_some() && value.get("ended").is_some()
                    });
                if status {
                    Ok(TokenCheck::Accepted)
                } else {
                    Err("the admin API answered 200 without a link state".to_string())
                }
            }
            401 => Ok(TokenCheck::Refused),
            status => Err(format!("the admin API answered {status} with the token")),
        }
    }
}

fn client() -> Result<reqwest::Client> {
    reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(REQUEST_TIMEOUT)
        .user_agent(concat!("zdx-share-setup/", env!("CARGO_PKG_VERSION")))
        .build()
        .context("build the HTTP client")
}

/// A transport error without the request URL (which holds no secret, but
/// is noise in a retry line).
fn describe(error: &reqwest::Error) -> String {
    let kind = if error.is_timeout() {
        "timed out"
    } else if error.is_connect() {
        "could not connect"
    } else {
        "request failed"
    };
    let mut source = std::error::Error::source(error);
    let mut detail = None;
    while let Some(inner) = source {
        detail = Some(inner.to_string());
        source = inner.source();
    }
    match detail {
        Some(detail) => format!("{kind}: {detail}"),
        None => kind.to_string(),
    }
}

struct Answer {
    status: u16,
    cache_control: String,
    robots_tag: String,
    body: Vec<u8>,
}

impl Answer {
    fn error_code(&self) -> Option<String> {
        serde_json::from_slice::<serde_json::Value>(&self.body)
            .ok()?
            .get("error")?
            .as_str()
            .map(str::to_string)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum AdminTokenState {
    Set,
    Missing,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TokenCheck {
    Accepted,
    Refused,
}

/// Opt-in check against the real Worker running locally:
/// `cd apps/share && bunx wrangler dev --local --ip 127.0.0.1 --port 8789
/// --var PUBLIC_ORIGIN:http://127.0.0.1:8789 --var ADMIN_TOKEN:<token>`, then
/// `ZDX_SHARE_WORKER_TEST_URL=http://127.0.0.1:8789 ZDX_SHARE_WORKER_TEST_TOKEN=<token>
/// cargo test -p zdx-engine share_setup::verify`.
#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn real_local_worker_passes_the_checks() {
        let (Ok(url), Ok(token)) = (
            std::env::var("ZDX_SHARE_WORKER_TEST_URL"),
            std::env::var("ZDX_SHARE_WORKER_TEST_TOKEN"),
        ) else {
            return;
        };
        let checks = Checks::new().unwrap();
        assert_eq!(checks.fingerprint(&url).await, Ok(AdminTokenState::Set));
        let token = AdminToken::from_config(&token).unwrap();
        assert_eq!(
            checks.authorized(&url, &token).await,
            Ok(TokenCheck::Accepted)
        );
        let wrong = AdminToken::generate().unwrap();
        assert_eq!(
            checks.authorized(&url, &wrong).await,
            Ok(TokenCheck::Refused)
        );
    }
}
