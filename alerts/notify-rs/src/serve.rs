//! serve streams every queued message to one consumer and deletes a file
//! once its ACK arrives. Delivery is at-least-once: an un-ACKed message
//! survives the connection and is offered again.
//!
//! Two design constraints shape this file:
//!
//! * Exactly one consumer may listen on a queue. The flock on
//!   `.serve.lock` enforces that at the only shared resource producers and
//!   consumers meet: the queue directory itself. An exclusive flock releases
//!   automatically when its fd is closed, so an abrupt end handles teardown.
//!
//! * Inotify is consumed on its own thread and translated into wakeups on
//!   a single-slot channel. The channel intentionally drops when full:
//!   oversaturated wakeups carry no information, serve rescans the whole
//!   directory on every wake anyway. Queue events only need to signal "look
//!   again", and any number of them collapses into one pending wakeup.

use std::collections::HashSet;
use std::fs;
use std::io::{self, BufRead, Read, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

use anyhow::{anyhow, Context, Result};
use crossbeam_channel::{select, Receiver, Sender};
use inotify::{Inotify, WatchMask};
use rustix::fs::FlockOperation;
use std::os::unix::io::AsFd;

use crate::queue::{ensure_queue, queue_dir, Ack, Message, TYPE_CLOSE, TYPE_NOTIFICATION};

/// 1MiB cap per ACK/message line: the stream peers over SSH and its stdin,
/// and one malformed or hostile line must not grow the buffer without
/// bound.
const MAX_LINE: usize = 1024 * 1024;

/// TODO: the ACK reader thread can fall behind under heavy ACK bursts;
/// consider a bounded channel with non-blocking sends instead of the
/// unbounded one, so ACK backpressure never stalls sending the backlog.
pub fn serve(args: &[String]) -> Result<()> {
    let f = crate::flags::parse(&["queue"], args).context("-queue flag")?;
    let dir = match f.flag("queue", "").into_owned() {
        d if !d.is_empty() => std::path::PathBuf::from(d),
        _ => queue_dir()?,
    };
    ensure_queue(&dir)?;

    let _lock = lock_queue(&dir)?;

    let (wake_tx, wake_rx) = crossbeam_channel::bounded::<()>(1);
    let (watch_err_tx, watch_err_rx) = crossbeam_channel::bounded::<anyhow::Error>(1);
    watch_queue(dir.clone(), wake_tx, watch_err_tx);

    serve_stream(
        &dir,
        Box::new(io::stdin()),
        &mut io::stdout().lock(),
        &wake_rx,
        &watch_err_rx,
        &mut io::stderr().lock(),
    )
}

/// watch_queue spawns the inotify reader thread and runs until the process
/// exits; it never needs to be stopped because it owns no work worth
/// finishing (see the module docs for the wakeup channel's contract).
fn watch_queue(dir: PathBuf, wake: Sender<()>, watch_err: Sender<anyhow::Error>) {
    std::thread::spawn(move || {
        if let Err(e) = run_watcher(&dir, wake) {
            // The main loop exits on this error; dropping it silently
            // would leave serve running with a dead watch.
            let _ = watch_err.send(e);
        }
    });
}

/// Blocking reads are the right shape here: the thread has nothing else to
/// do but wait for events, and interesenting errors (queue renamed or
/// deleted) arrive as normal inotify events plus a failed read at teardown.
fn run_watcher(dir: &Path, wake: Sender<()>) -> anyhow::Result<()> {
    let mut inotify = Inotify::init().context("inotify init")?;

    let mask = WatchMask::CREATE
        | WatchMask::MOVED_TO
        | WatchMask::CLOSE_WRITE
        | WatchMask::DELETE_SELF
        | WatchMask::MOVE_SELF;
    inotify.watches().add(dir, mask).context("watch queue")?;

    let mut buffer = [0u8; 4096];
    loop {
        match inotify.read_events_blocking(&mut buffer) {
            Ok(_) => {
                // A full wakeup channel loses nothing: the next wake fires
                // the rescan anyway.
                let _ = wake.try_send(());
            }
            // The queue directory was renamed or deleted, or the watch hit
            // an event overflow: serve must shut down rather than
            // silently stop delivering.
            Err(e) => return Err(anyhow::Error::from(e)),
        }
    }
}

/// serve_stream is the testable core. It streams every queued message to
/// out, rescans the queue on every wakeup, and deletes the file of each
/// acknowledged message. It returns when in closes — the consumer hung up
/// — after processing the ACKs it already received.
///
/// ACKs are read on their own thread because the main loop would otherwise
/// block on a fixed interleaving: it cannot know whether the next
/// interesting thing happens on the ACK side or the queue side.
pub fn serve_stream(
    dir: &Path,
    input: Box<dyn Read + Send>,
    out: &mut dyn Write,
    wake: &Receiver<()>,
    watch_err: &Receiver<anyhow::Error>,
    stderr: &mut dyn Write,
) -> Result<()> {
    let (ack_tx, ack_rx) = crossbeam_channel::unbounded::<Ack>();
    let (ack_done_tx, ack_done_rx) = crossbeam_channel::bounded::<Result<()>>(1);

    std::thread::spawn(move || {
        let mut reader = io::BufReader::new(input);
        let mut line = Vec::new();
        loop {
            line.clear();
            match reader.read_until(b'\n', &mut line) {
                Ok(0) => break, // EOF: consumer disconnected
                Ok(_) => {}
                Err(e) => {
                    let _ = ack_done_tx.send(Err(e).context("read ACK line"));
                    return;
                }
            }
            if line.len() > MAX_LINE {
                let _ = ack_done_tx.send(Err(anyhow!("invalid ACK: token too long")));
                return;
            }
            let line = match std::str::from_utf8(&line) {
                Ok(l) => l.trim_end_matches(['\n', '\r']),
                Err(e) => {
                    let _ = ack_done_tx.send(Err(anyhow!("invalid ACK: {e}")));
                    return;
                }
            };
            if line.is_empty() {
                continue;
            }
            match serde_json::from_str::<Ack>(line) {
                Ok(ack) => {
                    if ack_tx.send(ack).is_err() {
                        return; // main loop went away
                    }
                }
                Err(e) => {
                    let _ = ack_done_tx.send(Err(anyhow!("invalid ACK: {e}")));
                    return;
                }
            }
        }
        let _ = ack_done_tx.send(Ok(()));
    });

    let mut sent: HashSet<String> = HashSet::new();

    // After the ACK reader reports EOF, everything it already delivered
    // still counts: the consumer displayed those messages, so their files
    // must go instead of being redelivered to whoever connects next.
    let mut drain = false;

    send_pending(dir, out, stderr, &mut sent)?;

    loop {
        if drain {
            match ack_rx.try_recv() {
                Ok(ack) => handle_ack(dir, &mut sent, ack)?,
                Err(_) => return Ok(()),
            }
            continue;
        }

        select! {
            recv(ack_rx) -> ack => {
                if let Ok(ack) = ack {
                    handle_ack(dir, &mut sent, ack)?;
                }
                // A closed channel means nothing is ever delivered again.
            },

            recv(ack_done_rx) -> done => match done {
                Ok(Ok(())) => drain = true,
                Ok(Err(e)) => return Err(e).context("read ACK stream"),
                Err(_) => return Ok(()), // reader thread went away
            },

            recv(watch_err) -> err => {
                let err = err.map_err(|_| anyhow!("watch ended"))?;
                return Err(err.context("inotify"));
            },

            recv(wake) -> _ => {
                send_pending(dir, out, stderr, &mut sent)?;
            },
        }
    }
}

/// Queue scans must see a stabile path list. The inotify mark can be
/// interrupted or coalesce; rescanning bundled into one event loop tick, in
/// the fixed sort order, keeps stream's output deterministic regardless of
/// how the kernel ordered the underlying events.
fn send_pending(
    dir: &Path,
    out: &mut dyn Write,
    stderr: &mut dyn Write,
    sent: &mut HashSet<String>,
) -> Result<()> {
    let entries = fs::read_dir(dir).with_context(|| format!("read queue {}", dir.display()))?;
    let mut paths: Vec<_> = entries
        .filter_map(|e| e.ok())
        .filter(|e| {
            !e.file_type().map(|t| t.is_dir()).unwrap_or(true)
                && e.file_name().to_string_lossy().ends_with(".json")
        })
        .map(|e| e.path())
        .collect();
    paths.sort();

    for path in paths {
        let data = match fs::read(&path) {
            Ok(d) => d,
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            Err(e) => return Err(e).with_context(|| format!("read {}", path.display())),
        };

        // A broken or foreign file must not stop the queue: skipping keeps
        // the rest of the backlog flowing and leaves the file for a human
        // or a later code path to deal with.
        let mut m: Message = match serde_json::from_slice(&data) {
            Ok(m) => m,
            Err(e) => {
                writeln!(
                    stderr,
                    "Skipping invalid queue file {}: {e}",
                    path.display()
                )
                .ok();
                stderr.flush().ok();
                continue;
            }
        };
        if m.r#type.is_empty() {
            m.r#type = TYPE_NOTIFICATION.to_string();
        }
        if m.r#type != TYPE_NOTIFICATION && m.r#type != TYPE_CLOSE {
            writeln!(
                stderr,
                "Skipping queue file {} with unknown type {:?}",
                path.display(),
                m.r#type
            )
            .ok();
            stderr.flush().ok();
            continue;
        }
        if m.id.is_empty() || sent.contains(&m.id) {
            continue;
        }
        writeln!(out, "{}", serde_json::to_string(&m)?).context("send message")?;
        // One flush per message: consumers keys off the line boundary to
        // start the next SSH read, so buffered output would sit invisible
        // in our process.
        out.flush().ok();
        sent.insert(m.id);
    }
    Ok(())
}

/// A valid ACK must name one queue file, and only one: the file name is
/// derived from the ACK's ID with any directory component stripped, so a
/// crafted ID like `../something` can never escape the queue directory.
fn handle_ack(dir: &Path, sent: &mut HashSet<String>, ack: Ack) -> Result<()> {
    // An ACK can only retire a message this serve instance actually sent,
    // and its ID must be a plain filename component so the derived queue
    // path cannot escape the queue directory.
    if ack.id.is_empty()
        || !sent.contains(&ack.id)
        || Path::new(&ack.id)
            .file_name()
            .map(|name| name.to_string_lossy() != ack.id)
            .unwrap_or(true)
    {
        return Ok(());
    }
    let path = dir.join(format!("{}.json", ack.id));
    match fs::remove_file(&path) {
        Ok(()) => {}
        // A file that no longer exists was already deleted by some other
        // actor (a concurrent close flushed it); that outcome IS the
        // success path for at-least-once delivery.
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(e).context("remove acknowledged notification"),
    }
    sent.remove(&ack.id);
    Ok(())
}

/// The lock lives as long as the file handle; the kernel releases the
/// flock at close for us, including on panic or abrupt exit.
// The held File is never used by callers: the struct exists to keep the
// flock's lifetime — the kernel releases the lock when the fd closes, so
// its scope is the lock's scope.
// The file handle is private on purpose: its lifetime is the lock's
// lifetime, and dropping it closes the fd the kernel releases the lock on.
#[derive(Debug)]
pub struct QueueLock {
    #[allow(dead_code)]
    file: fs::File,
}

pub fn lock_queue(dir: &Path) -> Result<QueueLock> {
    let lock_path = dir.join(".serve.lock");
    let file = fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .mode(0o600)
        .open(&lock_path)
        .with_context(|| format!("open queue lock {}", lock_path.display()))?;

    // Take the exclusive lock nonblocking: failure here means "another
    // consume listener is running", which should surface to the user
    // instead of queueing behind it.
    match rustix::fs::flock(file.as_fd(), FlockOperation::NonBlockingLockExclusive) {
        Ok(()) => Ok(QueueLock { file }),
        Err(e) => Err(anyhow!(
            "another serve is already running for this queue directory; only one consume listener is supported"
        ))
        .with_context(|| format!("flock: {e}")),
    }
}

#[cfg(test)]
#[path = "serve_tests.rs"]
mod serve_tests;
