//! `$ZDX_HOME/state/share-setup.json`: the setup this machine made. It is
//! saved after the user confirmed a plan and before the first change, and it
//! records what lets a rerun tell setup's own resources from others: the tag
//! every deploy puts on the Worker's version (`setup_id`), and the bucket's
//! creation time, read right after Cloudflare confirmed setup's create.
//! Owner-only (0600), written whole through a temp file and rename.

use std::path::Path;

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use super::{Address, AdminToken};

const VERSION: u32 = 1;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct SetupState {
    pub version: u32,
    /// Random; every deploy tags the Worker version with it.
    pub setup_id: String,
    pub account_id: String,
    pub account_name: String,
    pub worker: String,
    pub bucket: String,
    pub address: Address,
    /// The address links use, once a deploy reported it.
    #[serde(default)]
    pub base_url: Option<String>,
    /// Setup asked Cloudflare to create the bucket.
    #[serde(default)]
    pub bucket_create_attempted: bool,
    /// The bucket's creation time as Cloudflare reports it, read right after
    /// Cloudflare confirmed setup's create.
    #[serde(default)]
    pub bucket_created: Option<String>,
    /// A deploy was started; a custom domain may be attached.
    #[serde(default)]
    pub deploy_attempted: bool,
    /// A token made by setup that the config does not hold yet. Saved before
    /// it is sent anywhere, so a rerun never needs a new one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending_admin_token: Option<AdminToken>,
    /// The pending token was given to wrangler, so the Worker may have it.
    #[serde(default)]
    pub pending_token_sent: bool,
    /// SHA-256 (hex) of the token a pending rotation replaces: a rerun sets
    /// the pending token again only over that one, never over a token
    /// someone set since.
    #[serde(default)]
    pub pending_replaces_sha256: Option<String>,
    /// When the last run finished with the config written.
    #[serde(default)]
    pub completed_at: Option<String>,
}

impl SetupState {
    pub fn new(
        setup_id: String,
        account_id: &str,
        account_name: &str,
        worker: &str,
        bucket: &str,
        address: Address,
    ) -> Self {
        Self {
            version: VERSION,
            setup_id,
            account_id: account_id.to_string(),
            account_name: account_name.to_string(),
            worker: worker.to_string(),
            bucket: bucket.to_string(),
            address,
            base_url: None,
            bucket_create_attempted: false,
            bucket_created: None,
            deploy_attempted: false,
            pending_admin_token: None,
            pending_token_sent: false,
            pending_replaces_sha256: None,
            completed_at: None,
        }
    }
}

/// `None` when there is no state file.
pub(crate) fn load(path: &Path) -> Result<Option<SetupState>> {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => {
            return Err(anyhow::Error::new(error).context(format!("read {}", path.display())));
        }
    };
    let state: SetupState = serde_json::from_str(&text)
        .with_context(|| format!("{} is not a share setup state file", path.display()))?;
    anyhow::ensure!(
        state.version == VERSION,
        "{} has version {}, which this zdx does not read",
        path.display(),
        state.version
    );
    Ok(Some(state))
}

pub(crate) fn save(path: &Path, state: &SetupState) -> Result<()> {
    let json = serde_json::to_string_pretty(state).context("encode the share setup state")?;
    super::config_file::write_private(path, format!("{json}\n").as_bytes())
}
