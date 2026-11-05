//! consume is the long-running local side: it owns the SSH connection to
//! the remote serve command, keeps the desktop notifier alive across
//! reconnects, and turns the stream into notifications, sound and close
//! D-Bus calls.
//!
//! Reconnect is part of the contract, not an error path: SSH links drop,
//! and redelivery via the ACK machinery recovers whatever the consumer
//! did not confirm. That is why a per-stream failure is logged, not fatal,
//! and why the backing-state container lives outside the loop.

use std::io::{self, BufReader, Write};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{anyhow, Context, Result};

use crate::desktop::{
    new_sound_player, DesktopNotifier, ExecCommander, SoundPlayer, DEFAULT_PLAYER,
    DEFAULT_SOUND_FILE,
};
use crate::flags;
use crate::queue::{Ack, Message, TYPE_CLOSE, TYPE_NOTIFICATION};
use crate::signals;

/// 1MiB cap per message line, same reasoning as on the serve side.
const MAX_LINE: usize = 1024 * 1024;

pub fn consume(args: &[String]) -> Result<()> {
    let f = flags::parse(
        &[
            "host",
            "remote-bin",
            "queue",
            "notify-send",
            "busctl",
            "player",
            "sound",
        ],
        args,
    )
    .context("consume flags")?;
    let host = f.flag("host", "").into_owned();
    if host.is_empty() {
        anyhow::bail!("consume requires -host");
    }
    let remote_bin = f.flag("remote-bin", "opencode-notify").into_owned();
    let queue = f.flag("queue", "").into_owned();
    let notify_send = f.flag("notify-send", "notify-send").into_owned();
    let busctl = f.flag("busctl", "busctl").into_owned();
    let player = f.flag("player", DEFAULT_PLAYER).into_owned();
    let sound = f.flag("sound", DEFAULT_SOUND_FILE).into_owned();

    let sound_file = expand_home(&sound).context("resolve sound file")?;

    signals::install();
    let run: Arc<dyn crate::desktop::Commander> = Arc::new(ExecCommander);
    let sound_cfg = new_sound_player(Arc::clone(&run), &player, sound_file);
    let notifier = DesktopNotifier::new(run, notify_send, busctl, Box::new(io::stderr()));

    eprintln!("Watching notifications from {host}");

    loop {
        if signals::interrupted() {
            return Ok(());
        }

        let err = consume_session(&host, &remote_bin, &queue, &notifier, &sound_cfg).err();
        if signals::interrupted() {
            return Ok(()); // the signal, not the connection, ended it
        }
        if let Some(err) = err {
            eprintln!("Connection ended: {err:#}");
        }

        // Fixed 3s backoff, checked in slices so a signal is honoured
        // without having to wait out the full sleep. No exponential
        // backoff on purpose: a dead remote is a real terminal state the
        // user must notice, not one to mute.
        eprintln!("Reconnecting in 3 seconds...");
        for _ in 0..60 {
            if signals::interrupted() {
                return Ok(());
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}

/// Runs one SSH session: `ssh -T host 'exec <bin> serve [-queue DIR]'`,
/// handles the stream, then closes its stdin so the remote serve knows
/// the consumer is gone and can flush the ACKs it already received.
fn consume_session(
    host: &str,
    remote_bin: &str,
    queue: &str,
    notifier: &DesktopNotifier,
    sound: &SoundPlayer,
) -> Result<()> {
    let mut remote_command = format!("exec {} serve", remote_quote(remote_bin));
    if !queue.is_empty() {
        remote_command.push_str(" -queue ");
        remote_command.push_str(&remote_quote(queue));
    }

    let mut child = Command::new("ssh")
        .args(["-T", host, &remote_command])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit()) // connection noise belongs on the terminal
        .spawn()
        .context("spawn ssh")?;

    let stdout = child.stdout.take().expect("ssh stdout was piped");
    let mut stdin = child.stdin.take().expect("ssh stdin was piped");

    let mut stderr = io::stderr().lock();
    let result = consume_stream(
        BufReader::new(stdout),
        &mut stdin,
        notifier,
        sound,
        &mut stderr,
    );

    // Drop the stdin handle explicitly before waiting: that is the signal
    // the remote's serve reads its stream on, so it drains its ack queue
    // before stopping.
    drop(stdin);
    let wait_result = child.wait().context("wait for ssh");

    result?;
    if signals::interrupted() {
        return Ok(()); // the signal, not the connection, ended it
    }
    wait_result.map(|_| ())
}

/// Reads encoded messages from `input`, handles each against the notifier
/// and the sound player, and ACKs every handled message to `out`.
///
/// ACK ordering is load-bearing: an ACK tells the remote it may delete the
/// queue file. Acking before a display succeeds causes permanent
/// redelivery on a broken desktop; acking a close before its D-Bus calls
/// finish causes the same. Everything that can fail before the ACK must
/// propagate so a reconnecting consumer is offered the message again.
pub fn consume_stream(
    mut input: impl std::io::BufRead,
    out: &mut dyn Write,
    notifier: &DesktopNotifier,
    sound: &SoundPlayer,
    stderr: &mut dyn Write,
) -> Result<()> {
    loop {
        let mut line = Vec::new();
        let n = match input.read_until(b'\n', &mut line) {
            Ok(n) => n,
            // A signal mid-read is a clean goodbye, not a stream failure:
            // dropping stdin below closes the remote's side gracefully.
            Err(e) if signals::interrupted() && e.kind() == io::ErrorKind::Interrupted => {
                return Ok(())
            }
            Err(e) => return Err(e).context("read message"),
        };
        if n == 0 {
            return Ok(()); // EOF: remote disconnect or clean shutdown
        }
        if line.len() > MAX_LINE {
            return Err(anyhow!("read message: token too long"));
        }
        let line = String::from_utf8(line).context("message is not UTF-8")?;
        let line = line.trim_end_matches(['\n', '\r']);

        let m: Message =
            serde_json::from_str(line).map_err(|e| anyhow!("invalid message from remote: {e}"))?;
        if m.id.is_empty() {
            return Err(anyhow!("message from remote without an ID"));
        }

        match m.r#type.as_str() {
            TYPE_CLOSE => {
                // Close failures warn instead of failing: the ACK must flow
                // or the close message itself would be redelivered forever.
                notifier.close_session(&m.session);
            }
            TYPE_NOTIFICATION | "" => {
                // "" : files written before the type field existed.
                notifier
                    .display(&m)
                    .map_err(|e| anyhow!("display notification: {e:#}"))?;
                if let Err(e) = sound.play() {
                    // Sound is cosmetic: warn and still ACK, or the
                    // displayed notification would be redelivered to the
                    // desktop for every reconnect.
                    writeln!(stderr, "opencode-notify: sound playback failed: {e:#}").ok();
                    stderr.flush().ok();
                }
            }
            other => {
                return Err(anyhow!("message from remote with unknown type {other:?}"));
            }
        }

        let ack = format!("{}\n", serde_json::to_string(&Ack { id: m.id.clone() })?);
        if let Err(e) = out.write_all(ack.as_bytes()) {
            if signals::interrupted() && e.kind() == io::ErrorKind::Interrupted {
                return Ok(());
            }
            return Err(e).context("send ACK");
        }
        out.flush().context("send ACK")?;
    }
}

/// Single-quotes for a POSIX shell, embedded via the `'\''` dance. Used on
/// the LOCAL side of quoting only, where "we control both ends" holds.
fn shell_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

/// A leading `~` is left unquoted deliberately: the value is expanded by
/// the REMOTE login shell to the remote home directory. Quoting it would
/// paste a literal tilde path through to `serve`, breaking the default
/// `-queue ~/.local/state/...` form users actually copy.
fn remote_quote(path: &str) -> String {
    if path.starts_with('~') {
        return path.to_string();
    }
    shell_quote(path)
}

/// Expands a leading `~` against the local user's home directory, mirroring
/// what a shell would do before this program runs unexpanded. Only `~`
/// (as the whole argument) and `~/rest` are treated specially: there is no
/// lookup of other users' homes, which `~user` would require.
fn expand_home(path: &str) -> Result<String> {
    if path != "~" && !path.starts_with("~/") {
        return Ok(path.to_string());
    }
    let home = std::env::var("HOME").context("cannot determine home directory")?;
    if path == "~" {
        return Ok(home);
    }
    Ok(format!("{}/{}", home, path[2..].trim_start_matches('/')))
}

#[cfg(test)]
#[path = "consume_tests.rs"]
mod consume_tests;
