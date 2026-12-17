//! `zdx share setup`: the terminal side of `zdx_engine::share_setup`
//! (arguments, questions, and output). The setup itself lives in the engine.

use std::io::{self, IsTerminal as _, Write as _};
use std::sync::mpsc;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use zdx_engine::config::paths;
use zdx_engine::core::interrupt;
use zdx_engine::share_setup::{self, Address, Checks, Environment, Options, Ui, WranglerCommand};

/// What `zdx share setup --help` explains after the flags.
pub const SETUP_AFTER_HELP: &str = "\
What it does, in your own Cloudflare account:
  1. Logs in to Cloudflare with wrangler (in your browser) when needed.
  2. Creates a private R2 bucket for page snapshots.
  3. Deploys the share Worker that comes with this zdx, with a daily cleanup
     of expired links and request logs off.
  4. Makes a random admin token and stores it as the Worker's secret.
  5. Checks the live Worker, then writes [telegram.share] to the global
     config ($ZDX_HOME/config.toml). Other settings stay as they are.
The Cloudflare login in step 1 can happen before the plan. Provisioning
(bucket, Worker, secret) and the ZDX config write wait for your
confirmation; --yes confirms the plan automatically.

Needs:
  - Node.js 22.19 or newer with npx (setup runs a pinned wrangler through
    npx), or ZDX_WRANGLER set to the absolute path of a wrangler executable.
  - A Cloudflare account with R2 turned on. R2 has a free tier, but
    Cloudflare asks for a payment method; setup never turns on paid services.
  - For --domain: a domain whose DNS is on Cloudflare in the same account,
    a hostname on it that has no DNS records yet, and a terminal (wrangler
    then asks before it changes an existing DNS record or another Worker's
    domain).

Run it again to finish an interrupted setup, or after a zdx upgrade to
update the Worker. It reuses the bucket, Worker, and admin token it made,
and never changes a Worker, bucket, or hostname it did not make. It does
not change a [telegram.share] it did not write, unless --replace-config
replaces it after backing up the config file.

After setup, restart the bot so it reads the settings:
  zdx service restart bot --queue
Then open an HTML artifact in the Mini App and tap Share.

Examples:
  zdx share setup                                  # asks, with defaults
  zdx share setup --dry-run                        # check tools, change nothing
  zdx share setup --domain share.example.com
  zdx share setup --workers-dev --account <ID> --yes";

#[derive(clap::Args, Debug)]
#[allow(clippy::struct_excessive_bools)]
pub struct SetupArgs {
    /// Cloudflare account ID or name (asked when the login can use several)
    #[arg(long, value_name = "ID")]
    pub account: Option<String>,

    /// Serve links at https://<worker>.<your-subdomain>.workers.dev (the
    /// default; no domain needed)
    #[arg(long, conflicts_with = "domain")]
    pub workers_dev: bool,

    /// Serve links at this hostname, for example share.example.com. Its
    /// domain must be on Cloudflare in the same account, the hostname must
    /// have no DNS records yet, and setup must run in a terminal
    #[arg(long, value_name = "HOSTNAME")]
    pub domain: Option<String>,

    /// Worker name [default: zdx-share]
    #[arg(long, value_name = "NAME")]
    pub worker: Option<String>,

    /// R2 bucket name [default: zdx-shares]
    #[arg(long, value_name = "NAME")]
    pub bucket: Option<String>,

    /// Do not ask: use the defaults and confirm the plan automatically.
    /// Several Cloudflare accounts still need --account
    #[arg(short, long)]
    pub yes: bool,

    /// Replace a [telegram.share] that this setup did not write (the config
    /// file is backed up first)
    #[arg(long)]
    pub replace_config: bool,

    /// Give the Worker a new admin token. The old token stops working;
    /// existing links stay
    #[arg(long)]
    pub rotate_token: bool,

    /// Check the tools and build the Worker locally. Changes nothing and
    /// contacts no Cloudflare API
    #[arg(long)]
    pub dry_run: bool,

    /// Seconds to wait for a new address to answer
    #[arg(long, value_name = "SECONDS", default_value_t = share_setup::DEFAULT_WAIT.as_secs())]
    pub wait: u64,
}

/// Runs `zdx share setup`.
///
/// # Errors
/// Returns the setup's error, which says what to do next.
pub async fn setup(args: SetupArgs) -> Result<()> {
    let address = match (args.workers_dev, args.domain.as_deref()) {
        (true, _) => Some(Address::WorkersDev),
        (false, Some(domain)) => Some(Address::CustomDomain(share_setup::normalize_hostname(
            domain,
        )?)),
        (false, None) => None,
    };
    let options = Options {
        account: args.account,
        address,
        worker: args.worker,
        bucket: args.bucket,
        yes: args.yes,
        replace_config: args.replace_config,
        rotate_token: args.rotate_token,
        dry_run: args.dry_run,
        wait: Duration::from_secs(args.wait),
    };
    let path = std::env::var_os("PATH");
    let env = Environment {
        config_path: paths::config_path(),
        state_path: share_setup::state_path(),
        worker_source: zdx_assets::SHARE_WORKER_SOURCE,
        wrangler: WranglerCommand::locate(std::env::var_os("ZDX_WRANGLER"), path.as_deref())?,
        lookup_host: &share_setup::lookup_host,
        checks: Checks::new()?,
        inherit_stdio: true,
        terminal: io::stdin().is_terminal() && io::stdout().is_terminal(),
    };
    share_setup::run(&options, env, &mut TerminalUi).await
}

/// Prints to stdout and reads answers from stdin. Ctrl+C at a question
/// stops setup (the process-wide handler only sets a flag).
struct TerminalUi;

impl Ui for TerminalUi {
    fn say(&mut self, text: &str) {
        println!("{text}");
    }

    fn ask(&mut self, prompt: &str) -> Result<Option<String>> {
        let mut stdout = io::stdout();
        write!(stdout, "{prompt}: ").context("write the question")?;
        stdout.flush().context("write the question")?;
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let mut line = String::new();
            let read = io::stdin().read_line(&mut line).map(|n| (n, line));
            let _ = tx.send(read);
        });
        loop {
            match rx.recv_timeout(Duration::from_millis(100)) {
                Ok(read) => {
                    let (n, line) = read.context("read the answer")?;
                    if n == 0 {
                        println!();
                        return Ok(None);
                    }
                    return Ok(Some(line.trim_end_matches(['\r', '\n']).to_string()));
                }
                Err(mpsc::RecvTimeoutError::Timeout) if interrupt::is_interrupted() => {
                    println!();
                    return Err(interrupt::InterruptedError.into());
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => bail!("read the answer"),
            }
        }
    }
}
