//! The local desktop side of the consumer: displaying notifications with
//! notify-send, closing them again over the freedesktop D-Bus API, and
//! playing an arrival sound.
//!
//! The ID bookkeeping is the fragile part and worth spelling out: a
//! notification only becomes closable if notify-send's `--print-id` is
//! supported (libnotify 0.8+). When it is, the daemon's ID is recorded per
//! OpenCode session so later close requests can dismiss them. When it is
//! not, the notification still displays — losing it would be worse than
//! being unable to auto-close it.
//!
//! Notifier state must survive SSH reconnects (notifications outlive the
//! connection by design), so it is constructed once per `consume`, not
//! once per session.

use std::collections::HashMap;
use std::io::{self, Write};
use std::process::Command;
use std::sync::{Arc, Mutex};

use anyhow::{anyhow, Context, Result};

use crate::queue::Message;

pub const DEFAULT_PLAYER: &str = "paplay";
pub const DEFAULT_SOUND_FILE: &str = "/usr/share/sounds/freedesktop/stereo/message-new-instant.oga";

/// Runs external programs. Every desktop interaction funnels through this
/// trait so tests can assert the exact command lines built for
/// notify-send, busctl and sound players without executing them.
pub trait Commander: Send + Sync {
    /// Runs the program, returning its stdout; non-zero exits are errors.
    fn output(&self, name: &str, args: &[&str]) -> io::Result<String>;
    /// Same, but stdout+stderr merged (for diagnostics from tools whose
    /// interesting output lands on stderr).
    fn combined_output(&self, name: &str, args: &[&str]) -> io::Result<String>;
    /// Backgrounds the program. The implementation must reap it so
    /// repeated sounds never pile up as zombies.
    fn start(&self, name: &str, args: &[&str]) -> io::Result<()>;
}

/// Runs programs with std::process::Command.
pub struct ExecCommander;

impl Commander for ExecCommander {
    fn output(&self, name: &str, args: &[&str]) -> io::Result<String> {
        let out = Command::new(name).args(args).output()?;
        if !out.status.success() {
            return Err(io::Error::other(format!("exit status {}", out.status)));
        }
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    }

    fn combined_output(&self, name: &str, args: &[&str]) -> io::Result<String> {
        let out = Command::new(name).args(args).output()?;
        let mut combined = out.stdout;
        combined.extend_from_slice(&out.stderr);
        if !out.status.success() {
            return Err(io::Error::other(format!(
                "exit status {}: {}",
                out.status,
                String::from_utf8_lossy(&combined).trim()
            )));
        }
        Ok(String::from_utf8_lossy(&combined).into_owned())
    }

    fn start(&self, name: &str, args: &[&str]) -> io::Result<()> {
        let mut child = Command::new(name).args(args).spawn()?;
        std::thread::spawn(move || {
            let _ = child.wait(); // reap: sound players fire many, once per message
        });
        Ok(())
    }
}

pub struct DesktopNotifier {
    run: Arc<dyn Commander>,
    notify_send: String,
    busctl: String,
    stderr: Mutex<Box<dyn Write + Send>>,
    displayed: Mutex<HashMap<String, Vec<u32>>>,
}

impl DesktopNotifier {
    pub fn new(
        run: Arc<dyn Commander>,
        notify_send: impl Into<String>,
        busctl: impl Into<String>,
        stderr: Box<dyn Write + Send>,
    ) -> Self {
        Self {
            run,
            notify_send: notify_send.into(),
            busctl: busctl.into(),
            stderr: Mutex::new(stderr),
            displayed: Mutex::new(HashMap::new()),
        }
    }

    /// Shows the notification. Recordable daemon IDs require --print-id; an
    /// older notify-send rejects the whole invocation without displaying
    /// anything, so fall back to a plain display that cannot be closed
    /// rather than dropping the message.
    pub fn display(&self, m: &Message) -> Result<()> {
        let recordable = match self
            .run
            .output(&self.notify_send, &["--print-id", &m.title, &m.message])
        {
            Ok(out) => Some(out),
            Err(e) => {
                writeln!(
                    self.stderr(),
                    "opencode-notify: notify-send --print-id failed: {e}"
                )
                .ok();
                // The fallback's captured output is diagnostics only: it is
                // loud garbage, not a daemon ID, and must not be recorded.
                self.display_unclosable(m)?;
                None
            }
        };
        if let Some(out) = recordable {
            // A daemon ID is expected on stdout, but not guaranteed: log
            // anything unexpected and keep the pipeline flowing — the
            // message was displayed and must still be ACKed.
            match out.trim().parse::<u32>() {
                Ok(daemon_id) => {
                    if !m.session.is_empty() {
                        self.displayed
                            .lock()
                            .expect("displayed lock")
                            .entry(m.session.clone())
                            .or_default()
                            .push(daemon_id);
                    }
                }
                Err(e) => {
                    writeln!(
                        self.stderr(),
                        "opencode-notify: unexpected notify-send output {:?}: {e}",
                        out
                    )
                    .ok();
                }
            }
        }
        Ok(())
    }

    /// The ID-free display used if --print-id is unsupported.
    fn display_unclosable(&self, m: &Message) -> Result<String> {
        self.run
            .combined_output(&self.notify_send, &[&m.title, &m.message])
            .map_err(|e| anyhow!("notify-send failed: {e}"))
    }

    /// Dismisses every notification the session still has on screen. Every
    /// failure warns but never propagates: a notification may already be
    /// gone, and a close that failed loudly would block its ACK and be
    /// redelivered forever.
    pub fn close_session(&self, session: &str) {
        let ids = self
            .displayed
            .lock()
            .expect("displayed lock")
            .remove(session);
        for id in ids.into_iter().flatten() {
            let id_str = id.to_string();
            let result = self.run.combined_output(
                &self.busctl,
                &[
                    "--user",
                    "call",
                    "org.freedesktop.Notifications",
                    "/org/freedesktop/Notifications",
                    "org.freedesktop.Notifications",
                    "CloseNotification",
                    "u",
                    &id_str,
                ],
            );
            if let Err(e) = result {
                writeln!(
                    self.stderr(),
                    "opencode-notify: close notification {id}: {e}"
                )
                .ok();
            }
        }
    }

    #[cfg(test)]
    pub(crate) fn seed_displayed(&self, session: &str, ids: Vec<u32>) {
        self.displayed
            .lock()
            .expect("displayed lock")
            .insert(session.to_string(), ids);
    }

    #[cfg(test)]
    pub(crate) fn displayed_for(this: &Self, session: &str) -> Vec<u32> {
        this.displayed
            .lock()
            .expect("displayed lock")
            .get(session)
            .cloned()
            .unwrap_or_default()
    }

    fn stderr(&self) -> std::sync::MutexGuard<'_, Box<dyn Write + Send>> {
        self.stderr.lock().expect("stderr lock")
    }
}

/// Plays a sound file with an external player. Either an empty player
/// command or an empty file means "no sound", because both halves are
/// independently configurable and either may legitimately be switched off.
pub struct SoundPlayer {
    run: Arc<dyn Commander>,
    bin: Option<String>,
    args: Vec<String>,
    file: String,
}

/// The player spec is words: first word is the binary, the rest arguments
/// before the file. Splitting on whitespace is deliberate (config is a
/// single string), and quoting inside it is not supported on purpose: the
/// file argument is always appended as the last argument, never parsed
/// out of the spec.
pub fn new_sound_player(
    run: Arc<dyn Commander>,
    player_spec: &str,
    file: impl Into<String>,
) -> SoundPlayer {
    let mut words = player_spec.split_whitespace();
    SoundPlayer {
        bin: words.next().map(str::to_string),
        args: words.map(str::to_string).collect(),
        run,
        file: file.into(),
    }
}

impl SoundPlayer {
    fn enabled(&self) -> bool {
        self.bin.is_some() && !self.file.is_empty()
    }

    /// Fires off asynchronously. It must not block the notification loop,
    /// which is also why the return happens as soon as the process starts.
    pub fn play(&self) -> Result<()> {
        if !self.enabled() {
            return Ok(());
        }
        let bin = self.bin.as_ref().expect("enabled implies bin");
        let mut args: Vec<&str> = self.args.iter().map(String::as_str).collect();
        args.push(&self.file);
        self.run
            .start(bin, &args)
            .with_context(|| format!("start sound player {bin}"))
    }
}

/// Shared test fake: records every built command so tests can assert the
/// exact invocations without executing libnotify, D-Bus, a player or ssh.
#[cfg(test)]
pub(crate) mod test_support {
    use super::*;
    use std::collections::HashMap;

    pub struct RecordingCommander {
        state: Mutex<RecordingState>,
    }

    #[derive(Default)]
    struct RecordingState {
        calls: Vec<RecordedCommand>,
        stdout: HashMap<String, String>,
        /// Keyed "method/name" or "/name" (any method of that program) so
        /// tests can fail e.g. output() while combined_output() succeeds.
        fail: HashMap<String, String>,
    }

    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct RecordedCommand {
        pub method: &'static str,
        pub name: String,
        pub args: Vec<String>,
    }

    impl RecordingCommander {
        pub fn new(
            stdout: impl IntoIterator<Item = (&'static str, &'static str)>,
            fail: impl IntoIterator<Item = (&'static str, &'static str)>,
        ) -> Self {
            let mut state = RecordingState::default();
            for (k, v) in stdout {
                state.stdout.insert(k.into(), v.into());
            }
            for (k, v) in fail {
                state.fail.insert(k.into(), v.into());
            }
            Self {
                state: Mutex::new(state),
            }
        }

        pub fn calls_to(&self, method: &str, name: &str) -> Vec<RecordedCommand> {
            self.state
                .lock()
                .unwrap()
                .calls
                .iter()
                .filter(|c| c.method == method && c.name == name)
                .cloned()
                .collect()
        }

        pub fn total_calls(&self) -> usize {
            self.state.lock().unwrap().calls.len()
        }

        fn record(&self, method: &'static str, name: &str, args: &[&str]) -> io::Result<String> {
            let mut state = self.state.lock().unwrap();
            state.calls.push(RecordedCommand {
                method,
                name: name.to_string(),
                args: args.iter().map(|s| s.to_string()).collect(),
            });
            if let Some(msg) = state
                .fail
                .get(&format!("{method}/{name}"))
                .or_else(|| state.fail.get(&format!("/{name}")))
            {
                return Err(io::Error::other(msg.clone()));
            }
            Ok(state.stdout.get(name).cloned().unwrap_or_default())
        }
    }

    impl Commander for RecordingCommander {
        fn output(&self, name: &str, args: &[&str]) -> io::Result<String> {
            self.record("output", name, args)
        }
        fn combined_output(&self, name: &str, args: &[&str]) -> io::Result<String> {
            self.record("combined_output", name, args)
        }
        fn start(&self, name: &str, args: &[&str]) -> io::Result<()> {
            self.record("start", name, args).map(|_| ())
        }
    }
}

#[cfg(test)]
#[path = "desktop_tests.rs"]
mod desktop_tests;
