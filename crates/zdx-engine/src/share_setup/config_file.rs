//! The global config file as setup reads and writes it. Only
//! `[telegram.share]` changes; every other line stays as it is. Errors name
//! the file and the line, never the text: a malformed line can hold a token.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, anyhow, bail};
use toml_edit::{DocumentMut, Item, Table, value};

use crate::config::TelegramShareConfig;

/// `[telegram.share]` as the file sets it; `None` when the table is absent.
pub(crate) fn read_share(path: &Path) -> Result<Option<TelegramShareConfig>> {
    let Some(text) = read(path)? else {
        return Ok(None);
    };
    let doc: toml::Value = toml::from_str(&text)
        .map_err(|error| parse_error(path, &text, error.span().map(|span| span.start)))?;
    let Some(table) = doc.get("telegram").and_then(|t| t.get("share")) else {
        return Ok(None);
    };
    table.clone().try_into().map(Some).map_err(|_wrong_type| {
        anyhow!(
            "[telegram.share] in {} has a value of the wrong type; fix it before setup writes to it",
            path.display()
        )
    })
}

/// Whether setup can write `[telegram.share]` into this file, checked
/// before anything in Cloudflare changes.
pub(crate) fn check_editable(path: &Path) -> Result<()> {
    let target = target(path)?;
    let mut doc = document(&target)?;
    share_table(&mut doc, &target).map(|_| ())
}

/// Writes `[telegram.share]`. A missing file starts from the commented
/// template; a symlinked file is written through to its target; the file
/// ends owner-only.
pub(crate) fn save_share(path: &Path, share: &TelegramShareConfig) -> Result<()> {
    let target = target(path)?;
    let mut doc = document(&target)?;
    let table = share_table(&mut doc, &target)?;
    table["enabled"] = value(share.enabled);
    table["base_url"] = value(share.base_url.as_str());
    match share.admin_token.as_deref() {
        Some(token) => table["admin_token"] = value(token),
        None => {
            table.remove("admin_token");
        }
    }
    write_private(&target, doc.to_string().as_bytes())
}

/// Copies the config file next to itself, owner-only, before it is replaced.
pub(crate) fn backup(path: &Path) -> Result<PathBuf> {
    let target = target(path)?;
    let stamp = chrono::Utc::now().format("%Y%m%dT%H%M%SZ");
    let name = format!(
        "{}.before-share-setup-{stamp}",
        target
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("config.toml")
    );
    let backup = target.with_file_name(name);
    let bytes = std::fs::read(&target).with_context(|| format!("read {}", target.display()))?;
    write_private(&backup, &bytes)?;
    Ok(backup)
}

/// Makes the file (through a symlink, its target) owner-only.
pub(crate) fn make_private(path: &Path) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let target = target(path)?;
        std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o600))
            .with_context(|| format!("make {} owner-only", target.display()))?;
    }
    #[cfg(not(unix))]
    let _ = path;
    Ok(())
}

/// Whether `[telegram.server]` is on.
pub(crate) fn mini_app_enabled(path: &Path) -> bool {
    read(path)
        .ok()
        .flatten()
        .and_then(|text| toml::from_str::<toml::Value>(&text).ok())
        .and_then(|doc| {
            doc.get("telegram")?
                .get("server")?
                .get("enabled")?
                .as_bool()
        })
        .unwrap_or(false)
}

/// The file to write: the path itself, or a symlink's existing target. A
/// symlink whose target is missing is refused, so a write never replaces
/// the link with a plain file.
fn target(path: &Path) -> Result<PathBuf> {
    match std::fs::symlink_metadata(path) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(path.to_path_buf()),
        Err(error) => Err(anyhow::Error::new(error).context(format!("read {}", path.display()))),
        Ok(meta) if meta.file_type().is_symlink() => {
            std::fs::canonicalize(path).with_context(|| {
                format!(
                    "{} is a symlink to a file that does not exist; fix the link first",
                    path.display()
                )
            })
        }
        Ok(_) => Ok(path.to_path_buf()),
    }
}

fn read(path: &Path) -> Result<Option<String>> {
    match std::fs::read_to_string(path) {
        Ok(text) => Ok(Some(text)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(anyhow::Error::new(error).context(format!("read {}", path.display()))),
    }
}

fn document(target: &Path) -> Result<DocumentMut> {
    let text =
        read(target)?.unwrap_or_else(|| crate::assets::bundled().default_config_toml.to_string());
    text.parse::<DocumentMut>()
        .map_err(|error| parse_error(target, &text, error.span().map(|span| span.start)))
}

fn share_table<'d>(doc: &'d mut DocumentMut, target: &Path) -> Result<&'d mut Table> {
    if doc.get("telegram").is_none() {
        let mut telegram = Table::new();
        telegram.set_implicit(true);
        doc["telegram"] = Item::Table(telegram);
    }
    let Some(telegram) = doc["telegram"].as_table_mut() else {
        bail!(
            "telegram in {} is not written as a [telegram] table; change it to one, then run setup again",
            target.display()
        );
    };
    if !telegram.get("share").is_some_and(Item::is_table) {
        if telegram.contains_key("share") {
            bail!(
                "telegram.share in {} is not written as a [telegram.share] table; change it to one, \
                 then run setup again",
                target.display()
            );
        }
        telegram["share"] = Item::Table(Table::new());
    }
    telegram["share"]
        .as_table_mut()
        .context("prepare [telegram.share]")
}

/// A parse error that names the line, not its text.
fn parse_error(path: &Path, text: &str, at: Option<usize>) -> anyhow::Error {
    let line = at.map(|at| text[..at.min(text.len())].matches('\n').count() + 1);
    match line {
        Some(line) => anyhow!(
            "{} does not parse as TOML (line {line}); fix it before setup writes to it",
            path.display()
        ),
        None => anyhow!(
            "{} does not parse as TOML; fix it before setup writes to it",
            path.display()
        ),
    }
}

/// Writes `bytes` to `path` through a temp file in the same directory and a
/// rename, owner-only (0600). A missing parent is created owner-only.
pub(crate) fn write_private(path: &Path, bytes: &[u8]) -> Result<()> {
    use std::io::Write as _;

    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    create_private_dir(parent)?;
    let mut temp = tempfile::Builder::new()
        .prefix(".zdx-share-setup-")
        .tempfile_in(parent)
        .with_context(|| format!("create a temp file in {}", parent.display()))?;
    // tempfile creates the file 0600 on unix.
    temp.write_all(bytes)
        .and_then(|()| temp.as_file().sync_all())
        .with_context(|| format!("write {}", path.display()))?;
    temp.persist(path)
        .map_err(|error| error.error)
        .with_context(|| format!("replace {}", path.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))
            .with_context(|| format!("make {} owner-only", path.display()))?;
    }
    Ok(())
}

/// Creates `dir` (and missing parents) owner-only; an existing one is left
/// as it is.
pub(crate) fn create_private_dir(dir: &Path) -> Result<()> {
    if dir.exists() {
        return Ok(());
    }
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt as _;
        builder.mode(0o700);
    }
    builder
        .create(dir)
        .with_context(|| format!("create {}", dir.display()))
}
