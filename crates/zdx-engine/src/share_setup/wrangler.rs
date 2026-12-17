//! Runs wrangler for `zdx share setup`.
//!
//! Every call runs in a private temp directory (so no wrangler config, `.env`,
//! or `node_modules` of the caller's folder is picked up), with metrics off,
//! log sanitizing forced on, `CI=false`, the variables in [`SCRUBBED_ENV`]
//! removed, and a fresh `WRANGLER_OUTPUT_FILE_PATH`: results and Cloudflare
//! error codes come from that ND-JSON file, not from wrangler's human output.
//! Captured calls get no stdin, so wrangler never starts a login or a prompt
//! on its own. A secret is passed on stdin only.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use serde::Deserialize;
use tokio::io::AsyncWriteExt as _;

use super::AdminToken;

/// The wrangler release setup runs through npx. Keep it equal to the version
/// `apps/share/bun.lock` pins (a test checks).
pub const WRANGLER_VERSION: &str = "4.174.0";

/// Oldest Node.js that runs [`WRANGLER_VERSION`] (its `engines.node`).
const MIN_NODE: (u64, u64, u64) = (22, 19, 0);

/// A wrangler call that hangs (a stalled download, an API that never
/// answers) is stopped after this.
const CALL_TIMEOUT: Duration = Duration::from_mins(15);

/// Cloudflare API error codes setup tells apart.
pub(crate) const CODE_WORKER_NOT_FOUND: i64 = 10007;
pub(crate) const CODE_WORKER_NOT_FOUND_ALT: i64 = 10090;
pub(crate) const CODE_BUCKET_NOT_FOUND: i64 = 10006;
/// `NotEntitled`: the account has no R2 subscription.
pub(crate) const CODE_R2_NOT_ENABLED: i64 = 10042;

/// How to start wrangler: `ZDX_WRANGLER`, or `npx --yes wrangler@<version>`.
#[derive(Debug, Clone)]
pub struct WranglerCommand {
    program: PathBuf,
    args: Vec<OsString>,
    describe: String,
}

impl WranglerCommand {
    /// `override_path` is `ZDX_WRANGLER` (an absolute path to a wrangler
    /// executable). Without it, wrangler runs through `npx` found on `path`,
    /// which needs Node.js new enough for [`WRANGLER_VERSION`].
    ///
    /// # Errors
    /// Returns an error naming the missing prerequisite.
    pub fn locate(override_path: Option<OsString>, path: Option<&std::ffi::OsStr>) -> Result<Self> {
        if let Some(program) = override_path.filter(|value| !value.is_empty()) {
            let program = PathBuf::from(program);
            if !program.is_absolute() {
                bail!(
                    "ZDX_WRANGLER must be an absolute path to a wrangler executable, not {}",
                    program.display()
                );
            }
            if !is_executable(&program) {
                bail!(
                    "ZDX_WRANGLER names {}, which is not an executable file",
                    program.display()
                );
            }
            return Ok(Self {
                describe: format!("{} (ZDX_WRANGLER)", program.display()),
                program,
                args: Vec::new(),
            });
        }
        let Some(npx) = find_on_path("npx", path) else {
            bail!(
                "Setup needs Node.js {}.{}.{} or newer with npx, to run wrangler {WRANGLER_VERSION}. \
                 Install Node.js (https://nodejs.org), or set ZDX_WRANGLER to a wrangler executable.",
                MIN_NODE.0,
                MIN_NODE.1,
                MIN_NODE.2
            );
        };
        let node =
            find_on_path("node", path).context("npx is installed but node is not on PATH")?;
        let mut probe = std::process::Command::new(&node);
        scrub(&mut probe);
        let output = probe
            .arg("--version")
            .stdin(Stdio::null())
            .output()
            .with_context(|| format!("run {} --version", node.display()))?;
        let reported = String::from_utf8_lossy(&output.stdout).trim().to_string();
        match parse_node_version(&reported) {
            Some(version) if version >= MIN_NODE => {}
            Some(_) => bail!(
                "wrangler {WRANGLER_VERSION} needs Node.js {}.{}.{} or newer; this node is {reported}. \
                 Update Node.js, or set ZDX_WRANGLER to a wrangler executable.",
                MIN_NODE.0,
                MIN_NODE.1,
                MIN_NODE.2
            ),
            None => bail!("could not read the Node.js version from `node --version`"),
        }
        Ok(Self {
            describe: format!("wrangler {WRANGLER_VERSION} through npx (Node.js {reported})"),
            program: npx,
            args: vec![
                "--yes".into(),
                format!("wrangler@{WRANGLER_VERSION}").into(),
            ],
        })
    }

    /// A shell script run by `/bin/sh`, for tests: executing a file that a
    /// parallel test's fork may still hold open for writing fails with
    /// "text file busy"; reading it does not.
    #[cfg(test)]
    pub(crate) fn shell_script(script: &Path) -> Self {
        Self {
            describe: script.display().to_string(),
            program: PathBuf::from("/bin/sh"),
            args: vec![script.as_os_str().to_os_string()],
        }
    }

    #[must_use]
    pub fn describe(&self) -> &str {
        &self.describe
    }
}

fn parse_node_version(text: &str) -> Option<(u64, u64, u64)> {
    let mut parts = text.trim().strip_prefix('v')?.split('.');
    let major = parts.next()?.parse().ok()?;
    let minor = parts.next()?.parse().ok()?;
    let patch = parts.next()?.split(['-', '+']).next()?.parse().ok()?;
    Some((major, minor, patch))
}

fn find_on_path(name: &str, path: Option<&std::ffi::OsStr>) -> Option<PathBuf> {
    std::env::split_paths(path?)
        .map(|dir| dir.join(name))
        .find(|candidate| is_executable(candidate))
}

fn is_executable(path: &Path) -> bool {
    let Ok(meta) = std::fs::metadata(path) else {
        return false;
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        meta.is_file() && meta.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        meta.is_file()
    }
}

/// One Cloudflare account wrangler can use.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Account {
    pub id: String,
    pub name: String,
}

/// `wrangler whoami --json` of a logged-in user.
#[derive(Debug, Clone)]
pub struct Identity {
    pub auth_type: String,
    pub email: Option<String>,
    pub accounts: Vec<Account>,
}

/// The Cloudflare error of a failed call, from the output file.
#[derive(Debug, Clone)]
pub(crate) struct Failure {
    pub code: Option<i64>,
    pub message: String,
}

impl Failure {
    fn has_code(&self, codes: &[i64]) -> bool {
        self.code.is_some_and(|code| codes.contains(&code))
    }
}

struct Outcome {
    success: bool,
    stdout: String,
    failure: Option<Failure>,
    deploy_targets: Option<Vec<String>>,
}

impl Outcome {
    /// The failure for an error message: wrangler's own text, never stdout.
    fn error(&self, what: &str) -> anyhow::Error {
        match &self.failure {
            Some(failure) => match failure.code {
                Some(code) => anyhow::anyhow!(
                    "{what} failed (Cloudflare error {code}): {}",
                    failure.message.trim()
                ),
                None => anyhow::anyhow!("{what} failed: {}", failure.message.trim()),
            },
            None => anyhow::anyhow!("{what} failed (wrangler gave no reason)"),
        }
    }
}

/// What `r2 bucket info` found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum BucketLookup {
    Missing,
    /// With Cloudflare's creation time, when it reported one.
    Exists(Option<String>),
    R2NotEnabled,
}

/// Public access to a bucket other than through the Worker.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct BucketExposure {
    pub r2_dev_url: bool,
    pub custom_domains: bool,
}

/// A running wrangler session: one private working directory for all calls.
pub(crate) struct Wrangler {
    command: WranglerCommand,
    dir: tempfile::TempDir,
    account_id: Option<String>,
    inherit_stdio: bool,
    calls: u32,
}

/// Inherited variables wrangler must not get: ones that send its API calls
/// (and the secret) to another host or environment, change which Worker a
/// command acts on, load other files into it, or make it answer its own
/// questions (Cloudflare CI), and ZDX's own credentials. `CI` is set to
/// `false` instead: in CI, wrangler answers "yes" to its own question about
/// taking over a DNS record or another Worker's domain, even on a terminal.
const SCRUBBED_ENV: &[&str] = &[
    "CLOUDFLARE_API_BASE_URL",
    "CF_API_BASE_URL",
    "WRANGLER_API_ENVIRONMENT",
    "WRANGLER_AUTH_DOMAIN",
    "WRANGLER_AUTH_URL",
    "WRANGLER_TOKEN_URL",
    "WRANGLER_CLIENT_ID",
    "CLOUDFLARE_ENV",
    "CLOUDFLARE_INCLUDE_PROCESS_ENV",
    "CLOUDFLARE_LOAD_DEV_VARS_FROM_DOT_ENV",
    "WRANGLER_CI_OVERRIDE_NAME",
    "WRANGLER_CI_MATCH_TAG",
    "WRANGLER_OUTPUT_FILE_DIRECTORY",
    "CF_PAGES",
    "WORKERS_CI",
    "ZDX_SHARE_ADMIN_TOKEN",
    "ZDX_TELEGRAM_BOT_TOKEN",
    "TELEGRAM_BOT_TOKEN",
];

fn scrub(command: &mut std::process::Command) {
    for name in SCRUBBED_ENV {
        command.env_remove(name);
    }
    command.env("CI", "false");
}

impl Wrangler {
    pub fn new(command: WranglerCommand, inherit_stdio: bool) -> Result<Self> {
        let mut builder = tempfile::Builder::new();
        builder.prefix("zdx-share-setup-");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            builder.permissions(std::fs::Permissions::from_mode(0o700));
        }
        let dir = builder
            .tempdir()
            .context("create a private temp directory for wrangler")?;
        Ok(Self {
            command,
            dir,
            account_id: None,
            inherit_stdio,
            calls: 0,
        })
    }

    pub fn dir(&self) -> &Path {
        self.dir.path()
    }

    /// Every later call works on this account (`CLOUDFLARE_ACCOUNT_ID`).
    pub fn use_account(&mut self, id: &str) {
        self.account_id = Some(id.to_string());
    }

    async fn run(&mut self, args: &[&str], input: Input<'_>) -> Result<Outcome> {
        // Nothing new starts after Ctrl+C.
        if crate::core::interrupt::is_interrupted() {
            return Err(crate::core::interrupt::InterruptedError.into());
        }
        self.calls += 1;
        let output_file = self.dir.path().join(format!("out-{}.ndjson", self.calls));
        let mut command = std::process::Command::new(&self.command.program);
        scrub(&mut command);
        let mut command = tokio::process::Command::from(command);
        command
            .args(&self.command.args)
            .args(args)
            .current_dir(self.dir.path())
            .env("WRANGLER_OUTPUT_FILE_PATH", &output_file)
            .env("WRANGLER_SEND_METRICS", "false")
            .env("WRANGLER_LOG_SANITIZE", "true")
            .kill_on_drop(true);
        match &self.account_id {
            Some(id) => command.env("CLOUDFLARE_ACCOUNT_ID", id),
            None => command.env_remove("CLOUDFLARE_ACCOUNT_ID"),
        };
        let attached = matches!(input, Input::Terminal) && self.inherit_stdio;
        if attached {
            command
                .stdin(Stdio::inherit())
                .stdout(Stdio::inherit())
                .stderr(Stdio::inherit());
        } else {
            command
                .env("WRANGLER_HIDE_BANNER", "true")
                .env("FORCE_COLOR", "0")
                .stdin(match input {
                    Input::Secret(_) => Stdio::piped(),
                    _ => Stdio::null(),
                })
                .stdout(Stdio::piped())
                .stderr(Stdio::piped());
        }
        let mut child = command
            .spawn()
            .with_context(|| format!("start {}", self.command.describe))?;
        if let Input::Secret(token) = input {
            let mut stdin = child.stdin.take().context("open wrangler stdin")?;
            stdin
                .write_all(token.expose().as_bytes())
                .await
                .context("pass the secret to wrangler on stdin")?;
            stdin.shutdown().await.ok();
            drop(stdin);
        }
        let output = tokio::time::timeout(CALL_TIMEOUT, child.wait_with_output())
            .await
            .with_context(|| {
                format!(
                    "wrangler {} did not finish within {} minutes",
                    args.first().copied().unwrap_or_default(),
                    CALL_TIMEOUT.as_secs() / 60
                )
            })?
            .context("wait for wrangler")?;
        // Ctrl+C reaches wrangler too; its failure is the interruption.
        if crate::core::interrupt::is_interrupted() {
            return Err(crate::core::interrupt::InterruptedError.into());
        }
        let (failure, deploy_targets) = read_output_file(&output_file);
        Ok(Outcome {
            success: output.status.success(),
            stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
            failure: failure.or_else(|| {
                (!output.status.success()).then(|| Failure {
                    code: None,
                    message: last_lines(&String::from_utf8_lossy(&output.stderr), 6),
                })
            }),
            deploy_targets,
        })
    }

    pub async fn version(&mut self) -> Result<String> {
        let out = self.run(&["--version"], Input::None).await?;
        if !out.success {
            return Err(out.error("wrangler --version"));
        }
        let version = out
            .stdout
            .lines()
            .map(str::trim)
            .rfind(|line| !line.is_empty())
            .unwrap_or_default()
            .to_string();
        if version.is_empty() {
            bail!("wrangler --version printed nothing");
        }
        Ok(version)
    }

    /// `None` when wrangler has no login.
    pub async fn whoami(&mut self) -> Result<Option<Identity>> {
        #[derive(Deserialize)]
        struct WhoAmI {
            #[serde(rename = "loggedIn")]
            logged_in: bool,
            #[serde(rename = "authType", default)]
            auth_type: Option<String>,
            #[serde(default)]
            email: Option<String>,
            #[serde(default)]
            accounts: Vec<Account>,
        }
        let out = self.run(&["whoami", "--json"], Input::None).await?;
        let parsed: Option<WhoAmI> = first_json(&out.stdout, '{');
        match parsed {
            Some(who) if !who.logged_in => Ok(None),
            Some(who) if out.success => Ok(Some(Identity {
                auth_type: who.auth_type.unwrap_or_else(|| "unknown".to_string()),
                email: who.email,
                accounts: who.accounts,
            })),
            _ => Err(out.error("wrangler whoami")),
        }
    }

    /// `wrangler login`, on the user's terminal when the session has one: it
    /// opens the browser.
    pub async fn login(&mut self) -> Result<()> {
        let out = self.run(&["login"], Input::Terminal).await?;
        if !out.success {
            return Err(out.error("wrangler login"));
        }
        Ok(())
    }

    pub async fn worker_exists(&mut self, name: &str) -> Result<bool> {
        let out = self
            .run(
                &["deployments", "list", "--name", name, "--json"],
                Input::None,
            )
            .await?;
        if out.success {
            return Ok(true);
        }
        if out
            .failure
            .as_ref()
            .is_some_and(|f| f.has_code(&[CODE_WORKER_NOT_FOUND, CODE_WORKER_NOT_FOUND_ALT]))
        {
            return Ok(false);
        }
        Err(out.error(&format!("Looking up the Worker {name}")))
    }

    pub async fn bucket(&mut self, name: &str) -> Result<BucketLookup> {
        #[derive(Deserialize)]
        struct Info {
            #[serde(default)]
            created: Option<String>,
        }
        let out = self
            .run(&["r2", "bucket", "info", name, "--json"], Input::None)
            .await?;
        if out.success {
            let created = first_json::<Info>(&out.stdout, '{')
                .and_then(|info| info.created)
                .filter(|created| !created.trim().is_empty());
            return Ok(BucketLookup::Exists(created));
        }
        match out.failure.as_ref().and_then(|f| f.code) {
            Some(CODE_BUCKET_NOT_FOUND) => Ok(BucketLookup::Missing),
            Some(CODE_R2_NOT_ENABLED) => Ok(BucketLookup::R2NotEnabled),
            _ => Err(out.error(&format!("Looking up the R2 bucket {name}"))),
        }
    }

    /// Whether the Worker's code is setup's: among its 10 most recent
    /// versions, the newest one not made by a secret change carries `tag`
    /// (`wrangler deploy --tag`). A later upload by anyone else fails this.
    pub async fn worker_is_tagged(&mut self, name: &str, tag: &str) -> Result<bool> {
        #[derive(Deserialize)]
        struct Version {
            #[serde(default)]
            annotations: std::collections::HashMap<String, serde_json::Value>,
        }
        let out = self
            .run(&["versions", "list", "--name", name, "--json"], Input::None)
            .await?;
        if !out.success {
            return Err(out.error(&format!("Listing the versions of the Worker {name}")));
        }
        let versions: Vec<Version> = first_json(&out.stdout, '[')
            .with_context(|| format!("read the version list of the Worker {name}"))?;
        let annotation = |version: &Version, key: &str| {
            version
                .annotations
                .get(key)
                .and_then(serde_json::Value::as_str)
                .map(str::to_string)
        };
        // wrangler lists them oldest first.
        let code = versions.iter().rev().find(|version| {
            annotation(version, "workers/triggered_by").as_deref() != Some("secret")
        });
        Ok(code.is_some_and(|version| annotation(version, "workers/tag").as_deref() == Some(tag)))
    }

    /// `false` when the account has no R2 subscription.
    pub async fn create_bucket(&mut self, name: &str) -> Result<bool> {
        let out = self
            .run(&["r2", "bucket", "create", name], Input::None)
            .await?;
        if out.success {
            return Ok(true);
        }
        if out
            .failure
            .as_ref()
            .is_some_and(|f| f.has_code(&[CODE_R2_NOT_ENABLED]))
        {
            return Ok(false);
        }
        Err(out.error(&format!("Creating the R2 bucket {name}")))
    }

    /// Reads the bucket's r2.dev URL and custom domains. An answer it cannot
    /// read counts as public: setup then refuses the bucket.
    pub async fn bucket_exposure(&mut self, name: &str) -> Result<BucketExposure> {
        let dev = self
            .run(&["r2", "bucket", "dev-url", "get", name], Input::None)
            .await?;
        if !dev.success {
            return Err(dev.error(&format!("Reading the r2.dev setting of {name}")));
        }
        let r2_dev_url = !dev
            .stdout
            .contains("Public access via the r2.dev URL is disabled");
        let domains = self
            .run(&["r2", "bucket", "domain", "list", name], Input::None)
            .await?;
        if !domains.success {
            return Err(domains.error(&format!("Listing the custom domains of {name}")));
        }
        let custom_domains = !domains
            .stdout
            .contains("There are no custom domains connected to this bucket");
        Ok(BucketExposure {
            r2_dev_url,
            custom_domains,
        })
    }

    /// `wrangler deploy`, on the user's terminal when the session has one,
    /// so wrangler can ask before it takes over anything. The version gets
    /// `tag`, by which a rerun knows the Worker is setup's own. Returns the
    /// addresses it serves.
    pub async fn deploy(&mut self, config: &Path, tag: &str) -> Result<Vec<String>> {
        let config = config.to_string_lossy().into_owned();
        let out = self
            .run(
                &[
                    "deploy",
                    "--config",
                    &config,
                    "--tag",
                    tag,
                    "--message",
                    "zdx share setup",
                ],
                Input::Terminal,
            )
            .await?;
        if !out.success {
            return Err(out.error("wrangler deploy"));
        }
        out.deploy_targets
            .context("wrangler deploy finished but did not report where the Worker runs")
    }

    /// `wrangler deploy --dry-run`: bundles the Worker locally, contacts no
    /// Cloudflare API.
    pub async fn build(&mut self, config: &Path, outdir: &Path) -> Result<()> {
        let config = config.to_string_lossy().into_owned();
        let outdir = outdir.to_string_lossy().into_owned();
        let out = self
            .run(
                &[
                    "deploy",
                    "--dry-run",
                    "--config",
                    &config,
                    "--outdir",
                    &outdir,
                ],
                Input::None,
            )
            .await?;
        if !out.success {
            return Err(out.error("Building the Worker (wrangler deploy --dry-run)"));
        }
        Ok(())
    }

    pub async fn secret_names(&mut self, worker: &str) -> Result<Vec<String>> {
        #[derive(Deserialize)]
        struct Secret {
            name: String,
        }
        let out = self
            .run(
                &["secret", "list", "--name", worker, "--format", "json"],
                Input::None,
            )
            .await?;
        if !out.success {
            return Err(out.error(&format!("Listing the secrets of {worker}")));
        }
        let secrets: Vec<Secret> = first_json(&out.stdout, '[')
            .with_context(|| format!("read the secret list of {worker}"))?;
        Ok(secrets.into_iter().map(|secret| secret.name).collect())
    }

    /// `wrangler secret put KEY --name WORKER`, the value on stdin. A failure
    /// reports only Cloudflare's error code, never wrangler's text.
    pub async fn put_secret(&mut self, worker: &str, key: &str, value: &AdminToken) -> Result<()> {
        let out = self
            .run(
                &["secret", "put", key, "--name", worker],
                Input::Secret(value),
            )
            .await?;
        if !out.success {
            match out.failure.and_then(|failure| failure.code) {
                Some(code) => {
                    bail!("Setting the {key} secret of {worker} failed (Cloudflare error {code})")
                }
                None => bail!("Setting the {key} secret of {worker} failed"),
            }
        }
        Ok(())
    }
}

enum Input<'a> {
    /// No stdin; output captured.
    None,
    /// The user's terminal (when the session allows it).
    Terminal,
    /// The value on stdin; output captured.
    Secret(&'a AdminToken),
}

/// The last `command-failed` entry and the targets of a `deploy` entry.
fn read_output_file(path: &Path) -> (Option<Failure>, Option<Vec<String>>) {
    #[derive(Deserialize)]
    struct Entry {
        #[serde(rename = "type")]
        kind: String,
        #[serde(default)]
        code: Option<serde_json::Value>,
        #[serde(default)]
        message: Option<String>,
        #[serde(default)]
        targets: Option<Vec<String>>,
    }
    let Ok(text) = std::fs::read_to_string(path) else {
        return (None, None);
    };
    let mut failure = None;
    let mut targets = None;
    for entry in text
        .lines()
        .filter_map(|line| serde_json::from_str::<Entry>(line).ok())
    {
        match entry.kind.as_str() {
            "command-failed" => {
                failure = Some(Failure {
                    code: entry.code.as_ref().and_then(|code| match code {
                        serde_json::Value::Number(n) => n.as_i64(),
                        serde_json::Value::String(s) => s.parse().ok(),
                        _ => None,
                    }),
                    message: entry.message.unwrap_or_default(),
                });
            }
            "deploy" => targets = entry.targets.or(Some(Vec::new())),
            _ => {}
        }
    }
    (failure, targets)
}

/// The first JSON value that starts with `open` in wrangler's stdout (it can
/// print notices before it).
fn first_json<T: serde::de::DeserializeOwned>(text: &str, open: char) -> Option<T> {
    let start = text.find(open)?;
    serde_json::Deserializer::from_str(&text[start..])
        .into_iter::<T>()
        .next()?
        .ok()
}

fn last_lines(text: &str, count: usize) -> String {
    let lines: Vec<&str> = text
        .lines()
        .filter(|line| !line.trim().is_empty())
        .collect();
    lines[lines.len().saturating_sub(count)..].join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pinned_wrangler_matches_the_share_lockfile() {
        let lock = include_str!("../../../../apps/share/bun.lock");
        assert!(
            lock.contains(&format!("\"wrangler@{WRANGLER_VERSION}\"")),
            "WRANGLER_VERSION must match the wrangler apps/share/bun.lock pins"
        );
    }

    #[test]
    fn node_versions_parse() {
        assert_eq!(parse_node_version("v22.19.0"), Some((22, 19, 0)));
        assert_eq!(parse_node_version("v26.3.1\n"), Some((26, 3, 1)));
        assert_eq!(parse_node_version("v23.0.0-nightly"), Some((23, 0, 0)));
        assert_eq!(parse_node_version("22.19.0"), None);
        assert!(parse_node_version("v22.18.9").unwrap() < MIN_NODE);
    }

    #[test]
    fn output_file_gives_failure_code_and_targets() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("out.ndjson");
        std::fs::write(
            &path,
            concat!(
                "{\"type\":\"wrangler-session\",\"version\":1}\n",
                "{\"type\":\"deploy\",\"version\":1,\"targets\":[\"https://a.example\"]}\n",
                "{\"type\":\"command-failed\",\"version\":1,\"code\":10042,\"message\":\"no R2\"}\n",
            ),
        )
        .unwrap();
        let (failure, targets) = read_output_file(&path);
        let failure = failure.unwrap();
        assert_eq!(failure.code, Some(10042));
        assert_eq!(failure.message, "no R2");
        assert_eq!(targets.unwrap(), vec!["https://a.example".to_string()]);
    }

    #[test]
    fn json_is_found_after_notices() {
        let parsed: Option<Vec<serde_json::Value>> =
            first_json("notice\n[{\"name\":\"A\"}]\nmore", '[');
        assert_eq!(parsed.unwrap().len(), 1);
    }
}
