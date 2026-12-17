//! The Worker project setup deploys: the canonical Worker source
//! (`apps/share/src/index.ts`, embedded in zdx) and a wrangler config made
//! for the user's account. Keep the shared settings in step with
//! `apps/share/wrangler.jsonc` (a test compares them).

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde_json::json;

use super::Address;

/// Same as `apps/share/wrangler.jsonc`.
pub(crate) const COMPATIBILITY_DATE: &str = "2026-12-01";
/// Same as `apps/share/wrangler.jsonc`: the daily sweep of expired links.
pub(crate) const CLEANUP_CRON: &str = "17 3 * * *";
/// The binding name the Worker reads (`env.SHARES`).
const BUCKET_BINDING: &str = "SHARES";

/// The wrangler config for this Worker, bucket, and address.
pub(crate) fn wrangler_config(worker: &str, bucket: &str, address: &Address) -> serde_json::Value {
    let mut config = json!({
        "name": worker,
        "main": "index.ts",
        "compatibility_date": COMPATIBILITY_DATE,
        // Only the chosen address serves the Worker: no preview or version
        // URLs where links or the admin API would also answer.
        "preview_urls": false,
        "r2_buckets": [{ "binding": BUCKET_BINDING, "bucket_name": bucket }],
        "triggers": { "crons": [CLEANUP_CRON] },
        // Request logs would hold link tokens (they are in the URL path).
        "observability": { "enabled": false },
        "logpush": false,
    });
    match address {
        Address::CustomDomain(host) => {
            config["workers_dev"] = json!(false);
            config["routes"] = json!([{ "pattern": host, "custom_domain": true }]);
            config["vars"] = json!({ "PUBLIC_ORIGIN": format!("https://{host}") });
        }
        // No PUBLIC_ORIGIN: the account's workers.dev subdomain is known only
        // after the deploy, and the Worker answers on that one address, so
        // it builds links from the request's origin.
        Address::WorkersDev => config["workers_dev"] = json!(true),
    }
    config
}

/// Writes the project into `dir` and returns its config path.
pub(crate) fn write(dir: &Path, source: &str, config: &serde_json::Value) -> Result<PathBuf> {
    std::fs::create_dir_all(dir).with_context(|| format!("create {}", dir.display()))?;
    std::fs::write(dir.join("index.ts"), source).context("write the Worker source")?;
    let path = dir.join("wrangler.json");
    let text = serde_json::to_string_pretty(config).context("encode the wrangler config")?;
    std::fs::write(&path, format!("{text}\n")).context("write the wrangler config")?;
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The maintainer's config, with `//` comments removed.
    fn maintainer_config() -> serde_json::Value {
        let text = include_str!("../../../../apps/share/wrangler.jsonc");
        let stripped: String = text
            .lines()
            .map(|line| match line.find("//") {
                Some(at) if !line[..at].contains('"') || line.trim_start().starts_with("//") => {
                    &line[..at]
                }
                _ => line,
            })
            .collect::<Vec<_>>()
            .join("\n");
        serde_json::from_str(&stripped)
            .expect("apps/share/wrangler.jsonc parses once comments are removed")
    }

    #[test]
    fn shared_settings_match_the_maintainer_config() {
        let maintainer = maintainer_config();
        let generated = wrangler_config("w", "b", &Address::WorkersDev);
        assert_eq!(
            maintainer["compatibility_date"],
            generated["compatibility_date"]
        );
        assert_eq!(maintainer["triggers"], generated["triggers"]);
        assert_eq!(maintainer["observability"], generated["observability"]);
        assert_eq!(maintainer["preview_urls"], generated["preview_urls"]);
        assert_eq!(
            maintainer["r2_buckets"][0]["binding"],
            generated["r2_buckets"][0]["binding"]
        );
        assert_eq!(maintainer["main"], "src/index.ts");
    }

    #[test]
    fn custom_domain_serves_only_that_host() {
        let config = wrangler_config(
            "zdx-share",
            "zdx-shares",
            &Address::CustomDomain("share.example.com".into()),
        );
        assert_eq!(config["workers_dev"], false);
        assert_eq!(config["preview_urls"], false);
        assert_eq!(
            config["routes"],
            json!([{ "pattern": "share.example.com", "custom_domain": true }])
        );
        assert_eq!(config["vars"]["PUBLIC_ORIGIN"], "https://share.example.com");
        assert_eq!(
            config["r2_buckets"],
            json!([{ "binding": "SHARES", "bucket_name": "zdx-shares" }])
        );
    }

    #[test]
    fn workers_dev_has_no_routes_or_vars() {
        let config = wrangler_config("zdx-share", "zdx-shares", &Address::WorkersDev);
        assert_eq!(config["workers_dev"], true);
        assert!(config.get("routes").is_none());
        assert!(config.get("vars").is_none());
    }
}
