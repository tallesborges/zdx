//! `zdx share setup`: sets up artifact sharing (SPEC §23) in the user's own
//! Cloudflare account. It drives wrangler (login, R2 bucket, Worker deploy,
//! secret), checks the deployed Worker live, and writes `[telegram.share]`
//! to the global config.
//!
//! Rules this module keeps:
//! - Nothing in Cloudflare or in the config changes before the user confirms
//!   the plan; `--dry-run` contacts no Cloudflare API at all.
//! - Setup changes only what it made: a Worker counts as its own when its
//!   current code (the newest version not made by a secret change) carries
//!   this setup's tag, a bucket when its creation time is the one setup
//!   recorded after Cloudflare confirmed the create; both are checked again
//!   right before the deploy. Anything else of that name is refused, so
//!   is a hostname that already resolves, and so is a `[telegram.share]` this
//!   setup did not write (unless `--replace-config`, after a backup). A custom
//!   domain is attached only on a terminal, where wrangler asks before it
//!   takes over a DNS record or another Worker's domain (without one, it does
//!   so silently).
//! - The admin token is made here, saved (owner-only) before it leaves the
//!   process, given to wrangler on stdin only, and sent to the Worker only
//!   right after the address answered as a zdx share Worker without it. It
//!   is never printed, and never replaced without `--rotate-token`.
//! - Paid services are never turned on: an account without R2 gets
//!   instructions, not an enrollment.
//! - One setup runs at a time (a lock next to the state file), and the config
//!   is read again before it is written.

mod config_file;
mod dns;
mod project;
mod state;
mod verify;
mod wrangler;

#[cfg(test)]
mod tests;

use std::fmt;
use std::fs::{File, OpenOptions, TryLockError};
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use base64::Engine as _;
pub use dns::{HostLookup, lookup as lookup_host};
use serde::{Deserialize, Serialize};
use state::SetupState;
pub use verify::Checks;
use verify::{AdminTokenState, TokenCheck};
use wrangler::{Account, BucketLookup, Identity, Wrangler};
pub use wrangler::{WRANGLER_VERSION, WranglerCommand};

use crate::config::TelegramShareConfig;
use crate::core::interrupt::{self, InterruptedError};

pub const DEFAULT_WORKER: &str = "zdx-share";
pub const DEFAULT_BUCKET: &str = "zdx-shares";
/// How long setup waits for a new address to answer.
pub const DEFAULT_WAIT: Duration = Duration::from_mins(3);
const ADMIN_SECRET: &str = "ADMIN_TOKEN";
const TOKEN_BYTES: usize = 32;
const MIN_TOKEN_LEN: usize = 32;

/// `$ZDX_HOME/state/share-setup.json`.
#[must_use]
pub fn state_path() -> PathBuf {
    crate::config::paths::zdx_home()
        .join("state")
        .join("share-setup.json")
}

/// Where links live.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "hostname", rename_all = "snake_case")]
pub enum Address {
    /// `https://<worker>.<account subdomain>.workers.dev`: no domain needed.
    WorkersDev,
    /// A hostname on a zone in the same Cloudflare account.
    CustomDomain(String),
}

/// The share Worker's admin token. `Debug` never shows it, and it reaches
/// other processes only on stdin.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct AdminToken(String);

impl AdminToken {
    /// 256 random bits from the OS, base64url (43 characters).
    pub(crate) fn generate() -> Result<Self> {
        let mut bytes = [0u8; TOKEN_BYTES];
        random_bytes(&mut bytes)?;
        Ok(Self(
            base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes),
        ))
    }

    /// A token from config, when it is long enough for the Worker.
    pub(crate) fn from_config(value: &str) -> Option<Self> {
        let value = value.trim();
        (value.len() >= MIN_TOKEN_LEN).then(|| Self(value.to_string()))
    }

    pub(crate) fn expose(&self) -> &str {
        &self.0
    }

    /// SHA-256 in hex, to recognize the token later without keeping it.
    pub(crate) fn sha256_hex(&self) -> String {
        use sha2::Digest as _;
        sha2::Sha256::digest(self.0.as_bytes()).iter().fold(
            String::with_capacity(64),
            |mut hex, byte| {
                use std::fmt::Write as _;
                let _ = write!(hex, "{byte:02x}");
                hex
            },
        )
    }
}

impl fmt::Debug for AdminToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("AdminToken(<redacted>)")
    }
}

#[cfg(unix)]
fn random_bytes(buf: &mut [u8]) -> Result<()> {
    use std::io::Read as _;
    File::open("/dev/urandom")
        .and_then(|mut file| file.read_exact(buf))
        .context("read random bytes from /dev/urandom")
}

#[cfg(not(unix))]
fn random_bytes(_buf: &mut [u8]) -> Result<()> {
    bail!("zdx share setup runs on macOS and Linux only")
}

/// The command's choices. Anything left `None` is asked, or taken from the
/// setup this machine already made.
#[derive(Debug, Clone)]
#[allow(clippy::struct_excessive_bools)] // independent command-line flags
pub struct Options {
    pub account: Option<String>,
    pub address: Option<Address>,
    pub worker: Option<String>,
    pub bucket: Option<String>,
    pub yes: bool,
    pub replace_config: bool,
    pub rotate_token: bool,
    pub dry_run: bool,
    pub wait: Duration,
}

/// How setup talks to the user.
pub trait Ui {
    /// Prints a block of text.
    fn say(&mut self, text: &str);
    /// Asks one question; `None` when no answer can be read (stdin closed).
    ///
    /// # Errors
    /// Returns an error when reading the answer fails or is interrupted.
    fn ask(&mut self, prompt: &str) -> Result<Option<String>>;
}

/// What setup works with.
pub struct Environment<'a> {
    /// The global config file (`$ZDX_HOME/config.toml`).
    pub config_path: PathBuf,
    /// `$ZDX_HOME/state/share-setup.json`.
    pub state_path: PathBuf,
    /// The Worker source to deploy (`apps/share/src/index.ts`).
    pub worker_source: &'a str,
    pub wrangler: WranglerCommand,
    pub lookup_host: &'a (dyn Fn(&str) -> Result<HostLookup> + Sync),
    pub checks: Checks,
    /// `wrangler login` and `wrangler deploy` share this process's stdin,
    /// stdout, and stderr.
    pub inherit_stdio: bool,
    /// Stdin and stdout are a terminal, so wrangler asks before it takes
    /// over a DNS record or another Worker's domain. Required to attach a
    /// custom domain.
    pub terminal: bool,
}

/// Runs setup.
///
/// # Errors
/// Returns an error, with what to do next, when a prerequisite is missing,
/// the user does not confirm, an existing resource or config is not setup's
/// own, or a Cloudflare step or the live check fails.
pub async fn run(options: &Options, env: Environment<'_>, ui: &mut dyn Ui) -> Result<()> {
    validate_options(options)?;
    let _lock = if options.dry_run {
        None
    } else {
        Some(lock(&env.state_path)?)
    };
    let state = state::load(&env.state_path)?;
    let current = config_file::read_share(&env.config_path)?;
    let mut flow = Flow {
        options,
        env,
        ui,
        state,
        current,
    };
    flow.run().await
}

/// One setup per home at a time: a second one would race on the state file,
/// the token, and the config.
fn lock(state_path: &Path) -> Result<SetupLock> {
    let path = state_path.with_file_name("share-setup.lock");
    if let Some(dir) = path.parent() {
        config_file::create_private_dir(dir)?;
    }
    let file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(&path)
        .with_context(|| format!("open {}", path.display()))?;
    match file.try_lock() {
        Ok(()) => Ok(SetupLock(file)),
        Err(TryLockError::WouldBlock) => {
            bail!("Another `zdx share setup` is running on this machine. Wait for it to finish.")
        }
        Err(TryLockError::Error(error)) => {
            Err(anyhow::Error::new(error).context(format!("lock {}", path.display())))
        }
    }
}

/// Unlocks before the file closes: a child forked meanwhile (wrangler, or
/// another thread's process) shares the open file and would keep the lock
/// until it execs.
struct SetupLock(File);

impl Drop for SetupLock {
    fn drop(&mut self) {
        let _ = self.0.unlock();
    }
}

struct Flow<'a, 'u> {
    options: &'a Options,
    env: Environment<'a>,
    ui: &'u mut dyn Ui,
    state: Option<SetupState>,
    current: Option<TelegramShareConfig>,
}

/// The admin tokens setup holds for this Worker, in the order it tries
/// them. A new token is made only when it holds none, or with
/// `--rotate-token`.
struct TokenPlan {
    candidates: Vec<AdminToken>,
    kind: TokenKind,
    /// The candidate the config holds, which needs no copy in the state file.
    in_config: Option<AdminToken>,
    /// Made in this run: the state's sent flag and replaced-token digest
    /// start over with it.
    fresh: bool,
    /// For a fresh token, the SHA-256 of the token it replaces.
    replaces: Option<String>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum TokenKind {
    /// Setup holds no token: a new one, set on the Worker if it has none.
    New,
    /// `--rotate-token`: always set on the Worker. A new token, or the one
    /// an unfinished rotation already gave to wrangler.
    Rotate,
    /// An earlier run already gave its token to wrangler: the Worker has it,
    /// or it is set again over the token it was meant to replace.
    Resend,
    /// The last run's token and the config's: whichever the Worker takes.
    Held,
}

impl TokenPlan {
    /// The token set on the Worker when it is set.
    fn first(&self) -> &AdminToken {
        &self.candidates[0]
    }

    /// The token to keep in the state file until the config holds it.
    fn pending(&self) -> Option<AdminToken> {
        let first = self.first();
        (self.in_config.as_ref() != Some(first)).then(|| first.clone())
    }

    fn describe(&self) -> &'static str {
        match (self.kind, self.candidates.len(), &self.in_config) {
            (TokenKind::New, _, _) => "make a new random token",
            (TokenKind::Rotate, _, _) if self.fresh => {
                "replace it with a new random token (the old token stops working; links stay)"
            }
            (TokenKind::Rotate, _, _) => {
                "replace it with the new token the last run made (the old token stops working; \
                 links stay)"
            }
            (TokenKind::Resend, _, _) => "finish setting the token the last run made",
            (TokenKind::Held, 1, Some(_)) => "keep the current token",
            (TokenKind::Held, 1, None) => "use the token the last run made",
            (TokenKind::Held, _, _) => {
                "keep the token the Worker has (the last run's or the config's)"
            }
        }
    }
}

/// What the inspection found, for the plan.
struct Findings {
    worker_exists: bool,
    bucket_exists: bool,
}

impl Flow<'_, '_> {
    async fn run(&mut self) -> Result<()> {
        self.ui.say(
            "Set up public links for HTML artifacts in your own Cloudflare account.\n\
             Setup creates a private R2 bucket and a Worker that serves the links, \
             makes an admin token, and saves the settings to the ZDX config.",
        );
        let replacing_config = self.check_existing_config()?;
        let mut wrangler = Wrangler::new(self.env.wrangler.clone(), self.env.inherit_stdio)?;
        self.ui.say(&format!(
            "\nChecking tools: {} (the first run can download it, which takes a minute)",
            self.env.wrangler.describe()
        ));
        let version = wrangler.version().await?;
        self.ui.say(&format!("  wrangler {version}"));

        if self.options.dry_run {
            return self.dry_run(&mut wrangler).await;
        }

        let identity = self.login(&mut wrangler).await?;
        let account = self.choose_account(&identity)?;
        wrangler.use_account(&account.id);
        let address = self.choose_address()?;
        if matches!(address, Address::CustomDomain(_)) && !self.env.terminal {
            bail!(
                "Attaching a custom domain needs a terminal: wrangler then asks before it takes \
                 over an existing DNS record or another Worker's domain, which it does silently \
                 without one. Run `zdx share setup` in a terminal, or use --workers-dev."
            );
        }
        let worker = choose_name(
            self.options.worker.as_deref(),
            self.state.as_ref().map(|s| s.worker.as_str()),
            DEFAULT_WORKER,
        );
        let bucket = choose_name(
            self.options.bucket.as_deref(),
            self.state.as_ref().map(|s| s.bucket.as_str()),
            DEFAULT_BUCKET,
        );
        let mut state = self.state_for(&account, &worker, &bucket, &address)?;

        self.ui.say("\nChecking Cloudflare (read only)...");
        let findings = self.inspect(&mut wrangler, &mut state).await?;
        let tokens = self.token_plan()?;
        self.show_plan(&state, &findings, &tokens, replacing_config);
        self.confirm()?;

        // A pending token that the config already holds stays until the run
        // completes: it is how a rerun recognizes that config as its own.
        if let Some(pending) = tokens.pending() {
            state.pending_admin_token = Some(pending);
        }
        if tokens.fresh {
            state.pending_token_sent = false;
            state.pending_replaces_sha256 = tokens.replaces.clone();
        }
        state::save(&self.env.state_path, &state)?;
        self.apply(
            &mut wrangler,
            &mut state,
            &findings,
            &tokens,
            replacing_config,
        )
        .await
    }

    /// Refuses a `[telegram.share]` this setup did not write, unless
    /// `--replace-config`, and a config file setup could not edit. Returns
    /// whether the config will be replaced.
    fn check_existing_config(&self) -> Result<bool> {
        config_file::check_editable(&self.env.config_path)?;
        let Some(current) = &self.current else {
            return Ok(false);
        };
        if self.config_is_ours() {
            return Ok(false);
        }
        if self.options.replace_config {
            return Ok(true);
        }
        bail!(
            "{} already has [telegram.share] ({}, base_url {}), which this setup did not write.\n\
             Setup stops here so that sharing keeps working as it is. To replace it with a new \
             Worker in your own account, run again with --replace-config: the current file is \
             backed up first, and links made through the old Worker keep working until they \
             expire (they can no longer be revoked from this ZDX).",
            self.env.config_path.display(),
            if current.enabled {
                "enabled"
            } else {
                "disabled"
            },
            current.base_url,
        )
    }

    /// The config holds what this setup wrote: its address, and either a
    /// finished run or the token the last run was about to save.
    fn config_is_ours(&self) -> bool {
        let (Some(state), Some(current)) = (&self.state, &self.current) else {
            return false;
        };
        let same_address =
            state.base_url.as_deref() == Some(current.base_url.trim_end_matches('/'));
        let pending_saved = state
            .pending_admin_token
            .as_ref()
            .is_some_and(|token| current.admin_token.as_deref() == Some(token.expose()));
        same_address && (state.completed_at.is_some() || pending_saved)
    }

    async fn dry_run(&mut self, wrangler: &mut Wrangler) -> Result<()> {
        let worker = choose_name(
            self.options.worker.as_deref(),
            self.state.as_ref().map(|s| s.worker.as_str()),
            DEFAULT_WORKER,
        );
        let bucket = choose_name(
            self.options.bucket.as_deref(),
            self.state.as_ref().map(|s| s.bucket.as_str()),
            DEFAULT_BUCKET,
        );
        let address = self
            .options
            .address
            .clone()
            .or_else(|| self.state.as_ref().map(|s| s.address.clone()))
            .unwrap_or(Address::WorkersDev);
        let config = project::wrangler_config(&worker, &bucket, &address);
        let dir = wrangler.dir().join("project");
        let config_path = project::write(&dir, self.env.worker_source, &config)?;
        self.ui
            .say("\nBuilding the Worker locally (wrangler deploy --dry-run)...");
        wrangler.build(&config_path, &dir.join("dist")).await?;
        let mut lines = vec![
            "  The Worker bundles, with its R2 binding (SHARES) and daily cleanup cron."
                .to_string(),
            "\nA real run would set up (after a Cloudflare login and your confirmation):"
                .to_string(),
            format!(
                "  Account      {}",
                self.options
                    .account
                    .as_deref()
                    .or(self.state.as_ref().map(|s| s.account_id.as_str()))
                    .unwrap_or("chosen after login")
            ),
            format!(
                "  Address      {}",
                describe_address(&address, &worker, None)
            ),
            format!("  Worker       {worker}"),
            format!("  R2 bucket    {bucket} (private)"),
            format!(
                "  ZDX config   [telegram.share] in {}",
                self.env.config_path.display()
            ),
        ];
        if let Address::CustomDomain(host) = &address {
            if !self.state.as_ref().is_some_and(|s| s.deploy_attempted) {
                lines.push(match (self.env.lookup_host)(host)? {
                    HostLookup::InUse => format!(
                        "  Note: {host} already has DNS records, so a real run would refuse it."
                    ),
                    HostLookup::Free => {
                        format!("  {host} has no DNS records yet: it can be attached.")
                    }
                });
            }
            if !self.env.terminal {
                lines.push(
                    "  Note: attaching a custom domain needs a terminal; run setup in one."
                        .to_string(),
                );
            }
        }
        lines.push(
            "\nDry run: nothing was sent to Cloudflare, and the ZDX config and setup state were \
             not changed."
                .to_string(),
        );
        self.ui.say(&lines.join("\n"));
        Ok(())
    }

    async fn login(&mut self, wrangler: &mut Wrangler) -> Result<Identity> {
        self.ui.say("\nChecking the Cloudflare login...");
        if let Some(identity) = wrangler.whoami().await? {
            self.say_identity(&identity);
            return Ok(identity);
        }
        // The browser login needs the user there: never start it from a run
        // without a terminal (a script, an agent).
        if !self.env.terminal {
            bail!(
                "Not logged in to Cloudflare. Run `zdx share setup` in a terminal to log in, or \
                 log in first with `npx wrangler@{WRANGLER_VERSION} login`."
            );
        }
        let go = if self.options.yes {
            true
        } else {
            self.ask_yes_no(
                "Not logged in to Cloudflare. Log in now in your browser?",
                true,
            )?
        };
        if !go {
            bail!(
                "Setup needs a Cloudflare login. Run `zdx share setup` again when you are ready."
            );
        }
        wrangler.login().await?;
        let Some(identity) = wrangler.whoami().await? else {
            bail!(
                "wrangler is still not logged in to Cloudflare. Run `zdx share setup` again to retry."
            );
        };
        self.say_identity(&identity);
        Ok(identity)
    }

    fn say_identity(&mut self, identity: &Identity) {
        let who = identity
            .email
            .as_deref()
            .unwrap_or("an account without an email");
        self.ui
            .say(&format!("  Logged in as {who} ({})", identity.auth_type));
    }

    fn choose_account(&mut self, identity: &Identity) -> Result<Account> {
        let accounts = &identity.accounts;
        if accounts.is_empty() {
            bail!("This Cloudflare login has no accounts it can use.");
        }
        let wanted = self
            .options
            .account
            .clone()
            .or_else(|| self.state.as_ref().map(|s| s.account_id.clone()));
        if let Some(wanted) = wanted {
            return find_account(accounts, &wanted);
        }
        if let [only] = accounts.as_slice() {
            self.ui
                .say(&format!("  Account: {} ({})", only.name, only.id));
            return Ok(only.clone());
        }
        if self.options.yes {
            bail!(
                "This Cloudflare login can use several accounts. Pass --account <ID>: {}.",
                list_accounts(accounts)
            );
        }
        let menu: Vec<String> = accounts
            .iter()
            .enumerate()
            .map(|(index, account)| format!("  {}) {} ({})", index + 1, account.name, account.id))
            .collect();
        self.ui.say(&format!(
            "\nWhich Cloudflare account should hold the share Worker?\n{}",
            menu.join("\n")
        ));
        loop {
            let answer =
                self.require_answer(&format!("Account (1-{})", accounts.len()), "--account <ID>")?;
            if let Some(account) = answer
                .trim()
                .parse::<usize>()
                .ok()
                .and_then(|n| n.checked_sub(1))
                .and_then(|i| accounts.get(i))
            {
                return Ok(account.clone());
            }
            self.ui.say("  Enter one of the numbers above.");
        }
    }

    fn choose_address(&mut self) -> Result<Address> {
        if let Some(address) = &self.options.address {
            return Ok(address.clone());
        }
        if let Some(state) = &self.state {
            return Ok(state.address.clone());
        }
        if self.options.yes {
            return Ok(Address::WorkersDev);
        }
        self.ui.say(
            "\nWhere should links live?\n  \
             1) A workers.dev address: https://zdx-share.<your-subdomain>.workers.dev. No domain needed.\n  \
             2) A hostname on a domain in this Cloudflare account, for example share.example.com.",
        );
        loop {
            let answer = self.ask_line("Address [1]", "--workers-dev or --domain <HOSTNAME>")?;
            match answer.trim() {
                "" | "1" => return Ok(Address::WorkersDev),
                "2" => break,
                _ => self.ui.say("  Enter 1 or 2."),
            }
        }
        loop {
            let answer = self.require_answer("Hostname", "--domain <HOSTNAME>")?;
            match normalize_hostname(&answer) {
                Ok(host) => return Ok(Address::CustomDomain(host)),
                Err(error) => self.ui.say(&format!("  {error}")),
            }
        }
    }

    /// The state for this setup: the saved one when it is the same setup, a
    /// new one when there is none. A different saved setup stops here.
    fn state_for(
        &self,
        account: &Account,
        worker: &str,
        bucket: &str,
        address: &Address,
    ) -> Result<SetupState> {
        let Some(saved) = &self.state else {
            let mut id = [0u8; 12];
            random_bytes(&mut id)?;
            let setup_id = format!(
                "zdx-share-setup-{}",
                base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(id)
            );
            return Ok(SetupState::new(
                setup_id,
                &account.id,
                &account.name,
                worker,
                bucket,
                address.clone(),
            ));
        };
        if saved.account_id == account.id
            && saved.worker == worker
            && saved.bucket == bucket
            && &saved.address == address
        {
            return Ok(saved.clone());
        }
        bail!(
            "This machine already set up sharing as Worker {} with bucket {} at {} in account {} ({}).\n\
             Setup only finishes or updates that setup, so that it never takes over something else. \
             To set up a different one, delete {} first (that deletes nothing in Cloudflare; \
             remove the old Worker and bucket in the Cloudflare dashboard if you no longer need them).",
            saved.worker,
            saved.bucket,
            describe_address(&saved.address, &saved.worker, saved.base_url.as_deref()),
            saved.account_name,
            saved.account_id,
            self.env.state_path.display(),
        )
    }

    /// Read-only checks that decide the plan, and every refusal.
    async fn inspect(
        &mut self,
        wrangler: &mut Wrangler,
        state: &mut SetupState,
    ) -> Result<Findings> {
        let worker_exists = wrangler.worker_exists(&state.worker).await?;
        if worker_exists && !self.worker_is_ours(wrangler, state).await? {
            bail!(
                "A Worker named {} already exists in account {}, and its current code is not \
                 what this setup deployed. Setup does not change it. Choose another name with \
                 --worker <NAME>.",
                state.worker,
                state.account_name
            );
        }
        let bucket_exists = match wrangler.bucket(&state.bucket).await? {
            BucketLookup::R2NotEnabled => bail!(r2_not_enabled(&state.account_id)),
            BucketLookup::Missing => false,
            BucketLookup::Exists(created) => {
                if !claim_bucket(state, created.as_deref()) {
                    bail!(foreign_bucket(state));
                }
                self.require_private_bucket(wrangler, &state.bucket).await?;
                true
            }
        };
        if let Address::CustomDomain(host) = &state.address
            && !state.deploy_attempted
            && (self.env.lookup_host)(host)? == HostLookup::InUse
        {
            bail!(
                "{host} already has DNS records (it resolves), so something else may use it. \
                 Setup does not take over a hostname: pick a new one, or use --workers-dev."
            );
        }
        Ok(Findings {
            worker_exists,
            bucket_exists,
        })
    }

    /// Only a saved setup can own a Worker, and only one whose current code
    /// carries its tag.
    async fn worker_is_ours(&self, wrangler: &mut Wrangler, state: &SetupState) -> Result<bool> {
        if self.state.is_none() {
            return Ok(false);
        }
        wrangler
            .worker_is_tagged(&state.worker, &state.setup_id)
            .await
    }

    /// Right before the deploy, after the confirmation that may have waited:
    /// the bucket is still the one setup recorded, and a Worker of that name
    /// is absent or still setup's.
    async fn recheck(&self, wrangler: &mut Wrangler, state: &SetupState) -> Result<()> {
        match wrangler.bucket(&state.bucket).await? {
            BucketLookup::Exists(Some(created))
                if state.bucket_created.as_deref() == Some(created.as_str()) => {}
            _ => bail!(
                "The R2 bucket {} is not the one setup recorded any more. Setup stops before the \
                 deploy; run it again to check.",
                state.bucket
            ),
        }
        if wrangler.worker_exists(&state.worker).await?
            && !wrangler
                .worker_is_tagged(&state.worker, &state.setup_id)
                .await?
        {
            bail!(
                "A Worker named {} appeared or changed in account {} while setup ran. Setup does \
                 not change it. Run setup again to check.",
                state.worker,
                state.account_name
            );
        }
        Ok(())
    }

    async fn require_private_bucket(
        &mut self,
        wrangler: &mut Wrangler,
        bucket: &str,
    ) -> Result<()> {
        let exposure = wrangler.bucket_exposure(bucket).await?;
        if exposure.r2_dev_url || exposure.custom_domains {
            bail!(
                "The R2 bucket {bucket} is reachable without the Worker ({}). Shared pages must \
                 only be served by the Worker, which checks expiry and revocation. Turn that \
                 access off (`wrangler r2 bucket dev-url disable {bucket}`, or remove the bucket's \
                 custom domain in the dashboard), then run setup again.",
                match (exposure.r2_dev_url, exposure.custom_domains) {
                    (true, true) => "its r2.dev URL is on and it has a custom domain",
                    (true, false) => "its r2.dev URL is on",
                    _ => "it has a custom domain",
                }
            );
        }
        Ok(())
    }

    fn token_plan(&self) -> Result<TokenPlan> {
        // Only a token this setup wrote into the config, never one from the
        // environment.
        let in_config = self
            .config_is_ours()
            .then(|| {
                self.current
                    .as_ref()
                    .and_then(|current| current.admin_token.as_deref())
                    .and_then(AdminToken::from_config)
            })
            .flatten();
        let sent_pending = self
            .state
            .as_ref()
            .filter(|state| state.pending_token_sent)
            .and_then(|state| state.pending_admin_token.clone());
        if self.options.rotate_token {
            // An unfinished rotation already gave its token to wrangler:
            // finish that one instead of losing it to a third token.
            if let Some(pending) = sent_pending {
                return Ok(TokenPlan {
                    candidates: vec![pending],
                    kind: TokenKind::Rotate,
                    in_config,
                    fresh: false,
                    replaces: None,
                });
            }
            let replaces = in_config.as_ref().map(AdminToken::sha256_hex);
            return Ok(TokenPlan {
                candidates: vec![AdminToken::generate()?],
                kind: TokenKind::Rotate,
                in_config,
                fresh: true,
                replaces,
            });
        }
        let mut candidates = Vec::new();
        let mut kind = TokenKind::Held;
        if let Some(state) = &self.state
            && let Some(pending) = &state.pending_admin_token
        {
            if state.pending_token_sent {
                kind = TokenKind::Resend;
            }
            candidates.push(pending.clone());
        }
        if let Some(token) = &in_config
            && !candidates.contains(token)
        {
            candidates.push(token.clone());
        }
        if candidates.is_empty() {
            return Ok(TokenPlan {
                candidates: vec![AdminToken::generate()?],
                kind: TokenKind::New,
                in_config,
                fresh: true,
                replaces: None,
            });
        }
        Ok(TokenPlan {
            candidates,
            kind,
            in_config,
            fresh: false,
            replaces: None,
        })
    }

    fn show_plan(
        &mut self,
        state: &SetupState,
        findings: &Findings,
        tokens: &TokenPlan,
        replacing_config: bool,
    ) {
        let mut lines = vec![
            "\nPlan (nothing has changed yet):".to_string(),
            format!(
                "  Account      {} ({})",
                state.account_name, state.account_id
            ),
            format!(
                "  Address      {}",
                describe_address(&state.address, &state.worker, state.base_url.as_deref())
            ),
            format!(
                "  Worker       {}: {}",
                state.worker,
                if findings.worker_exists {
                    "update it to the Worker of this zdx version"
                } else {
                    "create it"
                }
            ),
            format!(
                "  R2 bucket    {}: {}",
                state.bucket,
                if findings.bucket_exists {
                    "keep it (private)"
                } else {
                    "create it, private (no public URL)"
                }
            ),
            "  Cleanup      daily at 03:17 UTC, the Worker deletes expired links".to_string(),
            format!("  Admin token  {}", tokens.describe()),
            format!(
                "  ZDX config   [telegram.share] in {}{}",
                self.env.config_path.display(),
                if replacing_config {
                    " (replaces the current one; the file is backed up first)"
                } else {
                    " (other settings stay as they are)"
                }
            ),
        ];
        if let Address::CustomDomain(host) = &state.address
            && !state.deploy_attempted
        {
            lines.push(format!(
                "               Cloudflare adds the DNS record and certificate for {host}; \
                 its zone must be in this account."
            ));
        }
        lines.push(
            "Cost: the Workers Free plan and the R2 free tier cover light use. Setup does not buy \
             or turn on any paid plan."
                .to_string(),
        );
        self.ui.say(&lines.join("\n"));
    }

    fn confirm(&mut self) -> Result<()> {
        if self.options.yes {
            return Ok(());
        }
        if self.ask_yes_no("Make these changes?", false)? {
            Ok(())
        } else {
            bail!("Nothing was changed.")
        }
    }

    async fn apply(
        &mut self,
        wrangler: &mut Wrangler,
        state: &mut SetupState,
        findings: &Findings,
        tokens: &TokenPlan,
        replacing_config: bool,
    ) -> Result<()> {
        if !findings.bucket_exists {
            self.create_bucket(wrangler, state).await?;
        }
        self.require_private_bucket(wrangler, &state.bucket).await?;
        self.ui
            .say(&format!("  Bucket {} is private.", state.bucket));

        self.recheck(wrangler, state).await?;
        let base_url = self.deploy(wrangler, state).await?;

        let has_secret = wrangler
            .secret_names(&state.worker)
            .await?
            .iter()
            .any(|name| name == ADMIN_SECRET);
        let token = match tokens.kind {
            TokenKind::Rotate => {
                self.set_token(wrangler, state, tokens.first(), &base_url)
                    .await?
            }
            _ if !has_secret => {
                self.set_token(wrangler, state, tokens.first(), &base_url)
                    .await?
            }
            // An earlier run gave its token to wrangler: the Worker has it,
            // or still has the token that rotation replaces (then it is set
            // now, which finishes the rotation the user asked for). A Worker
            // with any other token stops setup.
            TokenKind::Resend => {
                let held = self.verify(&base_url, &tokens.candidates, false).await?;
                if &held == tokens.first() {
                    held
                } else if state.pending_replaces_sha256.as_deref()
                    == Some(held.sha256_hex().as_str())
                {
                    self.set_token(wrangler, state, tokens.first(), &base_url)
                        .await?
                } else {
                    bail!(
                        "The Worker's {ADMIN_SECRET} changed since the last run of setup, so setup \
                         does not set the token that run made over it. Run again with \
                         --rotate-token to give the Worker a new token."
                    );
                }
            }
            TokenKind::New | TokenKind::Held => {
                self.verify(&base_url, &tokens.candidates, false).await?
            }
        };
        self.ui.say(&format!(
            "  {base_url} answers as the share Worker and takes the admin token."
        ));

        if interrupt::is_interrupted() {
            return Err(InterruptedError.into());
        }
        self.write_config(&base_url, &token, replacing_config)?;
        state.pending_admin_token = None;
        state.pending_token_sent = false;
        state.pending_replaces_sha256 = None;
        state.completed_at = Some(chrono::Utc::now().to_rfc3339());
        state::save(&self.env.state_path, state)?;
        self.ui.say(&self.activation(&base_url));
        Ok(())
    }

    /// Gives `token` to the Worker (`wrangler secret put`, on stdin) and waits
    /// until the Worker takes it. A pending token is marked sent first.
    async fn set_token(
        &mut self,
        wrangler: &mut Wrangler,
        state: &mut SetupState,
        token: &AdminToken,
        base_url: &str,
    ) -> Result<AdminToken> {
        if state.pending_admin_token.as_ref() == Some(token) {
            state.pending_token_sent = true;
            state::save(&self.env.state_path, state)?;
        }
        self.ui
            .say(&format!("Setting the Worker's {ADMIN_SECRET} secret..."));
        wrangler
            .put_secret(&state.worker, ADMIN_SECRET, token)
            .await?;
        self.verify(base_url, std::slice::from_ref(token), true)
            .await
    }

    /// Creates the bucket, then records its creation time, by which a rerun
    /// knows the bucket is its own. A run that stops before recording it
    /// cannot claim the bucket later.
    async fn create_bucket(
        &mut self,
        wrangler: &mut Wrangler,
        state: &mut SetupState,
    ) -> Result<()> {
        self.ui
            .say(&format!("\nCreating the R2 bucket {}...", state.bucket));
        state.bucket_create_attempted = true;
        state.bucket_created = None;
        state::save(&self.env.state_path, state)?;
        if !wrangler.create_bucket(&state.bucket).await? {
            bail!(r2_not_enabled(&state.account_id));
        }
        for attempt in 0..3 {
            if attempt > 0 {
                tokio::time::sleep(Duration::from_secs(2)).await;
            }
            match wrangler.bucket(&state.bucket).await {
                Ok(BucketLookup::Exists(Some(created))) => {
                    state.bucket_created = Some(created);
                    state::save(&self.env.state_path, state)?;
                    return Ok(());
                }
                Err(error) if error.downcast_ref::<InterruptedError>().is_some() => {
                    return Err(error);
                }
                Ok(_) | Err(_) => {}
            }
        }
        bail!(
            "Cloudflare created the R2 bucket {bucket} but did not report its creation time, so \
             setup cannot recognize it as its own later. Delete the bucket {bucket} in the \
             Cloudflare dashboard (it is empty), then run setup again.",
            bucket = state.bucket
        )
    }

    async fn deploy(&mut self, wrangler: &mut Wrangler, state: &mut SetupState) -> Result<String> {
        let config = project::wrangler_config(&state.worker, &state.bucket, &state.address);
        let dir = wrangler.dir().join("project");
        let config_path = project::write(&dir, self.env.worker_source, &config)?;
        state.deploy_attempted = true;
        state::save(&self.env.state_path, state)?;
        self.ui.say(&format!(
            "\nDeploying the Worker {} with wrangler...",
            state.worker
        ));
        let targets = wrangler.deploy(&config_path, &state.setup_id).await?;
        let base_url = served_address(&state.address, &state.worker, &targets)?;
        if let Some(saved) = &state.base_url
            && saved != &base_url
        {
            bail!(
                "The Worker now answers at {base_url}, but setup made it for {saved}. Setup stops \
                 before the config changes; check the Worker's address in the Cloudflare dashboard."
            );
        }
        state.base_url = Some(base_url.clone());
        state::save(&self.env.state_path, state)?;
        Ok(base_url)
    }

    /// Waits until `base_url` answers as the share Worker, then returns the
    /// first of `tokens` it takes. A refusal right after the secret was set
    /// may be Cloudflare still rolling it out, so it is retried; otherwise a
    /// refusal of every token is final.
    async fn verify(
        &mut self,
        base_url: &str,
        tokens: &[AdminToken],
        just_set: bool,
    ) -> Result<AdminToken> {
        let wait = self.options.wait;
        let deadline = tokio::time::Instant::now() + wait;
        let mut said_waiting = false;
        loop {
            if interrupt::is_interrupted() {
                self.ui.say(
                    "Interrupted. The ZDX config was not changed. Run `zdx share setup` again to \
                     finish: it reuses what was created and the same admin token.",
                );
                return Err(InterruptedError.into());
            }
            let last = match self.env.checks.fingerprint(base_url).await {
                Ok(AdminTokenState::Set) => match self.first_accepted(base_url, tokens).await {
                    Ok(Some(token)) => return Ok(token),
                    Ok(None) if !just_set => bail!(
                        "The Worker at {base_url} has an {ADMIN_SECRET} that is not a token setup \
                         holds, so ZDX could not manage links. Setup does not replace a token on \
                         its own. Run again with --rotate-token to give the Worker a new token \
                         (the old one stops working; existing links stay)."
                    ),
                    Ok(None) => "the Worker does not take the new token yet".to_string(),
                    Err(why) => why,
                },
                Ok(AdminTokenState::Missing) => {
                    format!("the Worker does not see its {ADMIN_SECRET} yet")
                }
                Err(why) => why,
            };
            if tokio::time::Instant::now() >= deadline {
                bail!(
                    "{base_url} did not answer as the share Worker within {}s (last check: {last}).\n\
                     A new address can take a few minutes to work. Run `zdx share setup` again to \
                     finish: it reuses what was created and the same admin token. The ZDX config \
                     was not changed.",
                    wait.as_secs()
                );
            }
            if !said_waiting {
                said_waiting = true;
                self.ui.say(&format!(
                    "Waiting for {base_url} to answer (up to {}s; a new address can take a few minutes)...",
                    wait.as_secs()
                ));
            }
            tokio::time::sleep(self.env.checks.poll).await;
        }
    }

    /// Called right after the fingerprint passed for `base_url`.
    async fn first_accepted(
        &self,
        base_url: &str,
        tokens: &[AdminToken],
    ) -> Result<Option<AdminToken>, String> {
        for token in tokens {
            if self.env.checks.authorized(base_url, token).await? == TokenCheck::Accepted {
                return Ok(Some(token.clone()));
            }
        }
        Ok(None)
    }

    /// Writes `[telegram.share]` after reading it again: a change made while
    /// setup ran stops it instead of being overwritten.
    fn write_config(&mut self, base_url: &str, token: &AdminToken, replacing: bool) -> Result<()> {
        let path = self.env.config_path.clone();
        let now = config_file::read_share(&path)?;
        if !same_share(now.as_ref(), self.current.as_ref()) {
            bail!(
                "[telegram.share] in {} changed while setup ran. The ZDX config was not \
                 changed; run `zdx share setup` again.",
                path.display()
            );
        }
        let wanted = TelegramShareConfig {
            enabled: true,
            base_url: base_url.to_string(),
            admin_token: Some(token.expose().to_string()),
        };
        if same_share(now.as_ref(), Some(&wanted)) {
            config_file::make_private(&path)?;
            self.ui.say("  The ZDX config already has these settings.");
            return Ok(());
        }
        if replacing {
            let backup = config_file::backup(&path)?;
            self.ui
                .say(&format!("  Backed up the config to {}", backup.display()));
        }
        config_file::save_share(&path, &wanted)?;
        self.ui
            .say(&format!("  Saved [telegram.share] to {}", path.display()));
        Ok(())
    }

    fn activation(&self, base_url: &str) -> String {
        let mut text = format!(
            "\nDone. Sharing is set up at {base_url}.\n\
             Turn it on: restart the bot so it reads the new settings.\n  \
             zdx service restart bot --queue    (restarts once no turn is running)\n\
             If you run the bot by hand, stop `zdx bot` and start it again.\n\
             Then open an HTML artifact in the Mini App and tap Share. The bot log says \
             \"Artifact sharing is enabled\"."
        );
        if !config_file::mini_app_enabled(&self.env.config_path) {
            text.push_str(
                "\nNote: the Share button is in the Mini App, which is off in this config. \
                 Turn on [telegram.server] to use it.",
            );
        }
        text
    }

    fn ask_yes_no(&mut self, question: &str, default: bool) -> Result<bool> {
        let hint = if default { "[Y/n]" } else { "[y/N]" };
        loop {
            let answer = self.ask_line(&format!("{question} {hint}"), "--yes")?;
            match answer.trim().to_ascii_lowercase().as_str() {
                "" => return Ok(default),
                "y" | "yes" => return Ok(true),
                "n" | "no" => return Ok(false),
                _ => self.ui.say("  Answer y or n."),
            }
        }
    }

    fn require_answer(&mut self, prompt: &str, flag: &str) -> Result<String> {
        loop {
            let answer = self.ask_line(prompt, flag)?;
            if !answer.trim().is_empty() {
                return Ok(answer);
            }
        }
    }

    /// One answer; a closed stdin names the flag that answers it instead.
    fn ask_line(&mut self, prompt: &str, flag: &str) -> Result<String> {
        match self.ui.ask(prompt)? {
            Some(answer) => Ok(answer),
            None => {
                bail!("Setup needs an answer to \"{prompt}\" but cannot read one. Pass {flag}.")
            }
        }
    }
}

/// Whether an existing bucket is the one this setup created: its creation
/// time is the one setup recorded right after Cloudflare confirmed the
/// create. Nothing else counts, not even a confirmed create whose time was
/// never read: the bucket could have been replaced since.
fn claim_bucket(state: &SetupState, created: Option<&str>) -> bool {
    match (&state.bucket_created, created) {
        (Some(recorded), Some(created)) => recorded == created,
        _ => false,
    }
}

fn foreign_bucket(state: &SetupState) -> String {
    if state.bucket_create_attempted && state.bucket_created.is_none() {
        format!(
            "An R2 bucket named {bucket} exists in account {account}, but setup stopped while \
             creating it and did not record which bucket it made. Setup does not use a bucket it \
             cannot tell is its own. If no one else made it, delete it in the Cloudflare \
             dashboard (setup's would be empty) and run setup again.",
            bucket = state.bucket,
            account = state.account_name
        )
    } else {
        format!(
            "An R2 bucket named {} already exists in account {}, and setup on this machine did \
             not create it. Setup does not use it. Choose another name with --bucket <NAME>.",
            state.bucket, state.account_name
        )
    }
}

/// An account by exact ID, else by a name only one account has.
fn find_account(accounts: &[Account], wanted: &str) -> Result<Account> {
    if let Some(account) = accounts.iter().find(|a| a.id == wanted) {
        return Ok(account.clone());
    }
    let named: Vec<&Account> = accounts
        .iter()
        .filter(|a| a.name.eq_ignore_ascii_case(wanted))
        .collect();
    match named.as_slice() {
        [one] => Ok((*one).clone()),
        [] => bail!(
            "This Cloudflare login cannot use the account {wanted}. It can use: {}.",
            list_accounts(accounts)
        ),
        _ => bail!(
            "Several accounts are named {wanted}. Pass the account ID with --account: {}.",
            list_accounts(accounts)
        ),
    }
}

fn same_share(a: Option<&TelegramShareConfig>, b: Option<&TelegramShareConfig>) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(a), Some(b)) => {
            a.enabled == b.enabled
                && a.base_url.trim_end_matches('/') == b.base_url.trim_end_matches('/')
                && a.admin_token == b.admin_token
        }
        _ => false,
    }
}

fn choose_name(flag: Option<&str>, saved: Option<&str>, default: &str) -> String {
    flag.or(saved).unwrap_or(default).to_string()
}

fn r2_not_enabled(account_id: &str) -> String {
    format!(
        "R2 is not turned on for this Cloudflare account. Setup does not turn on paid services. \
         Turn on R2 in the dashboard (https://dash.cloudflare.com/{account_id}/r2/overview): its \
         free tier covers light use, but Cloudflare asks for a payment method. Then run \
         `zdx share setup` again."
    )
}

fn list_accounts(accounts: &[Account]) -> String {
    accounts
        .iter()
        .map(|a| format!("{} ({})", a.name, a.id))
        .collect::<Vec<_>>()
        .join(", ")
}

fn describe_address(address: &Address, worker: &str, base_url: Option<&str>) -> String {
    match (address, base_url) {
        (_, Some(url)) => url.to_string(),
        (Address::CustomDomain(host), None) => format!("https://{host} (custom domain)"),
        (Address::WorkersDev, None) => {
            format!("https://{worker}.<your workers.dev subdomain>.workers.dev")
        }
    }
}

/// The address links use, from what `wrangler deploy` reported (for
/// example `https://zdx-share.sub.workers.dev`, `share.example.com (custom
/// domain)`, `schedule: 17 3 * * *`). A custom domain must be among the
/// targets; a workers.dev target must be the Worker's own
/// `https://<worker>.<subdomain>.workers.dev`.
fn served_address(address: &Address, worker: &str, targets: &[String]) -> Result<String> {
    let normalized: Vec<String> = targets
        .iter()
        .filter_map(|t| t.split_whitespace().next())
        .map(|t| {
            let t = t.trim_end_matches('/');
            if t.contains("://") {
                t.to_string()
            } else {
                format!("https://{t}")
            }
        })
        .collect();
    match address {
        Address::CustomDomain(host) => {
            let wanted = format!("https://{host}");
            if normalized.iter().any(|t| t == &wanted) {
                Ok(wanted)
            } else {
                bail!(
                    "wrangler deployed the Worker but did not attach {host} (it reported: {}). \
                     Check that the domain's zone is in this Cloudflare account, then run setup again.",
                    targets.join(", ")
                )
            }
        }
        Address::WorkersDev => {
            let prefix = format!("https://{worker}.");
            normalized
                .into_iter()
                .find(|t| {
                    t.strip_prefix(&prefix)
                        .and_then(|rest| rest.strip_suffix(".workers.dev"))
                        .is_some_and(is_dns_label)
                })
                .with_context(|| {
                    format!(
                        "wrangler deployed the Worker but reported no workers.dev address (it \
                         reported: {}). Check the account's workers.dev subdomain in the \
                         Cloudflare dashboard (Workers & Pages), then run setup again.",
                        if targets.is_empty() {
                            "nothing".to_string()
                        } else {
                            targets.join(", ")
                        }
                    )
                })
        }
    }
}

fn validate_options(options: &Options) -> Result<()> {
    if let Some(worker) = &options.worker {
        anyhow::ensure!(
            is_dns_label(worker),
            "--worker must be 1-63 lowercase letters, digits, or dashes, not starting or ending \
             with a dash (it becomes part of the workers.dev address)"
        );
    }
    if let Some(bucket) = &options.bucket {
        anyhow::ensure!(
            bucket.len() >= 3 && is_dns_label(bucket),
            "--bucket must be 3-63 lowercase letters, digits, or dashes, not starting or ending \
             with a dash"
        );
    }
    if let Some(Address::CustomDomain(host)) = &options.address {
        normalize_hostname(host)?;
    }
    Ok(())
}

fn is_dns_label(label: &str) -> bool {
    (1..=63).contains(&label.len())
        && label
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        && !label.starts_with('-')
        && !label.ends_with('-')
}

/// A hostname for a custom domain: lowercase, at least two labels, no
/// scheme, path, port, wildcard, or IP address. `https://` and a trailing
/// `/` are dropped.
///
/// # Errors
/// Returns an error saying what is wrong with it.
pub fn normalize_hostname(input: &str) -> Result<String> {
    let host = input.trim().to_ascii_lowercase();
    let host = host.strip_prefix("https://").unwrap_or(&host);
    let host = host.strip_suffix('/').unwrap_or(host);
    let labels: Vec<&str> = host.split('.').collect();
    if host.len() > 253 || labels.len() < 2 || !labels.iter().all(|label| is_dns_label(label)) {
        bail!("{input:?} is not a hostname such as share.example.com");
    }
    if labels
        .last()
        .is_some_and(|tld| tld.bytes().all(|b| b.is_ascii_digit()))
    {
        bail!("{input:?} is an IP address; use a hostname such as share.example.com");
    }
    for platform in ["workers.dev", "pages.dev", "r2.dev"] {
        if host == platform || host.ends_with(&format!(".{platform}")) {
            bail!(
                "{input:?} is a Cloudflare platform address, not your own domain. \
                 For a workers.dev address use --workers-dev."
            );
        }
    }
    Ok(host.to_string())
}
