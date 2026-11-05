//! Queue storage: the durable JSON file per message, plus the enqueue and
//! close commands that write into it.
//!
//! Every producer writes one file per message and renames it into place,
//! so a reader racing the producer either sees a complete file or none at
//! all. That plus the ordered scan in `serve` is the whole concurrency
//! story: producers never conflict, and a close racing a serve is safe on
//! both sides (see `remove_queued_notifications`).

use std::env;
use std::fs;
use std::io::Write as _;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use tempfile::NamedTempFile;

use crate::flags;

pub const TYPE_NOTIFICATION: &str = "notification";
pub const TYPE_CLOSE: &str = "close";

/// One line of the serve stream, on disk as one file of the queue dir.
///
/// `session` and `session_title` are omitted when empty, and empty
/// omittance is meaningful: a notification with no `session` is uncloseable
/// (it can never be matched by a close request), and `session_title` exists
/// purely for display and carries no identity.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct Message {
    #[serde(rename = "type", default)]
    pub r#type: String, // TYPE_NOTIFICATION or TYPE_CLOSE
    pub id: String,
    /// OpenCode session that raised the message; the key close matches on.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub session: String,
    /// Human-readable name of that session *at enqueue time*, for display
    /// only: titles are neither stable nor unique, so matching on them is
    /// never attempted.
    #[serde(
        rename = "sessionTitle",
        default,
        skip_serializing_if = "String::is_empty"
    )]
    pub session_title: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub title: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub message: String,
    #[serde(default)]
    pub created: DateTime<Utc>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct Ack {
    pub id: String,
}

pub fn queue_dir() -> Result<PathBuf> {
    if let Some(dir) = env::var_os("OPENCODE_NOTIFY_QUEUE").filter(|d| !d.is_empty()) {
        return Ok(PathBuf::from(dir));
    }
    let home = env::var_os("HOME")
        .map(PathBuf::from)
        .filter(|d| !d.as_os_str().is_empty())
        .context("cannot determine home directory")?;
    Ok(home.join(".local/state/opencode-notify/pending"))
}

/// Pre-creating the directory keeps single write loops simple further up:
/// every caller needs the directory to exist, and only they know when.
pub fn ensure_queue(dir: &Path) -> Result<()> {
    if !dir
        .try_exists()
        .with_context(|| format!("check queue dir {}", dir.display()))?
    {
        fs::create_dir_all(dir).with_context(|| format!("create queue dir {}", dir.display()))?;
        fs::set_permissions(dir, fs::Permissions::from_mode(0o700))
            .with_context(|| format!("set queue dir permissions {}", dir.display()))?;
    }
    Ok(())
}

pub fn new_id() -> Result<String> {
    let mut buf = [0u8; 16];
    getrandom::fill(&mut buf).context("read random ID")?;
    Ok(buf.iter().map(|b| format!("{b:02x}")).collect())
}

/// Write a complete file, then rename it into place. Two consequences:
/// `serve` never reads a half-written message through the rename, and
/// concurrent producers never corrupt each other's content.
pub fn write_queue_file(dir: &Path, m: &Message) -> Result<()> {
    let tmp = NamedTempFile::new_in(dir).context("create queue temp file")?;
    tmp.as_file()
        .set_permissions(fs::Permissions::from_mode(0o600))
        .context("chmod queue temp file")?;

    let mut writer = tmp;
    writeln!(writer, "{}", serde_json::to_string(m)?).context("write queue file")?;
    writer.as_file().sync_all().context("fsync queue file")?;

    let target = dir.join(format!("{}.json", m.id));
    writer
        .into_temp_path()
        .persist(target)
        .map_err(|e| e.error)
        .context("rename queue file")?;
    Ok(())
}

pub fn enqueue(args: &[String]) -> Result<()> {
    let f = flags::parse(&["session", "session-title"], args).context("parse enqueue flags")?;
    if f.args.len() != 2 {
        anyhow::bail!("enqueue requires TITLE and MESSAGE");
    }

    let dir = queue_dir()?;
    ensure_queue(&dir)?;

    // call write_queue_file with the resolved flags; unknown past flags are
    // rejected before this point.
    write_queue_file(
        &dir,
        &Message {
            r#type: TYPE_NOTIFICATION.into(),
            id: new_id()?,
            session: f.flag("session", "").into_owned(),
            session_title: f.flag("session-title", "").into_owned(),
            title: f.args[0].clone(),
            message: f.args[1].clone(),
            created: Utc::now(),
        },
    )
}

/// close removes the queued notifications of that session, and queues a
/// close message for the ones the consumer already has on screen. The
/// separate steps let a close racing a multi-consumer close be idempotent
/// on each side: removals and the close message are no-ops if repeated.
pub fn close_notifications(args: &[String]) -> Result<()> {
    let f = flags::parse(&["session"], args).context("parse close flags")?;
    let session = f.flag("session", "").into_owned();
    if session.is_empty() {
        anyhow::bail!("close requires -session");
    }

    let dir = queue_dir()?;
    ensure_queue(&dir)?;
    remove_queued_notifications(&dir, &session)?;

    write_queue_file(
        &dir,
        &Message {
            r#type: TYPE_CLOSE.into(),
            id: new_id()?,
            session,
            ..Message::default()
        },
    )
}

/// Delete every queue file classified as a notification of `session`.
/// Files failing to parse stay put: those are serve's failure to report
/// and destroy one line, not close's to consume. A missing file at delete
/// time means an earlier close already removed it; that that outcome is a
/// successful one, the error is ignored here.
fn remove_queued_notifications(dir: &Path, session: &str) -> Result<()> {
    for entry in fs::read_dir(dir).with_context(|| format!("read queue {}", dir.display()))? {
        let entry = entry.context("read queue entry")?;
        if entry.file_type()?.is_dir() || !entry.file_name().to_string_lossy().ends_with(".json") {
            continue;
        }
        let path = entry.path();
        let data = match fs::read(&path) {
            Ok(d) => d,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => return Err(e).with_context(|| format!("read {}", path.display())),
        };
        let m: Message = match serde_json::from_slice(&data) {
            Ok(m) => m,
            Err(_) => continue,
        };
        if m.r#type == TYPE_NOTIFICATION && m.session == session {
            let _ = fs::remove_file(&path);
        }
    }
    Ok(())
}

#[cfg(test)]
#[path = "queue_tests.rs"]
mod queue_tests;
