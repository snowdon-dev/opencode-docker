//! Entry point: subcommand dispatch over the shared flag parser.
//!
//! Dispatch errors are reported as `opencode-notify: <what went wrong>` so
//! systemd users and shell callers can grep stdout/stderr separation
//! (help text on stdout, everything else on stderr).

mod consume;
mod desktop;
mod flags;
mod queue;
mod serve;
mod signals;

use std::io::Write as _;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.is_empty() {
        usage();
        std::process::exit(2);
    }

    let result = match args[0].as_str() {
        "enqueue" => queue::enqueue(&args[1..]),
        "close" => queue::close_notifications(&args[1..]),
        "serve" => serve::serve(&args[1..]),
        "consume" => consume::consume(&args[1..]),
        "help" | "-h" | "--help" => {
            usage();
            Ok(())
        }
        cmd => {
            usage();
            Err(anyhow::anyhow!("unknown command: {cmd}"))
        }
    };

    if let Err(err) = result {
        eprintln!("opencode-notify: {err:#}");
        std::process::exit(1);
    }
}

fn usage() {
    let mut out = std::io::stdout().lock();
    writeln!(
        out,
        r#"Usage:
  opencode-notify enqueue [-session ID] TITLE MESSAGE
  opencode-notify close -session ID
  opencode-notify serve [-queue DIR]
  opencode-notify consume -host HOST [-remote-bin PATH] [-queue DIR]
                          [-player CMD] [-sound FILE] [-notify-send PATH]
                          [-busctl PATH]

Commands:
  enqueue   Add a notification to the durable queue.
  close     Remove queued notifications for a session and tell the consumer
            to close the ones it already displayed.
  serve     Stream queued notifications over stdin/stdout.
  consume   Connect to the remote serve command over SSH.

Enqueue and close flags:
  -session ID    OpenCode session the notification belongs to. Lets close
                 dismiss the notifications of that session.
  -session-title TEXT
                 Title of that session, shown on screen. Display only:
                 enqueue cannot look up OpenCode sessions, so the caller
                 passes the title it resolved.

Consume flags:
  -player CMD      Local sound player command, e.g. paplay, mpv or aplay.
                   Words are split on spaces and the sound file is appended
                   as the last argument (default: {}).
  -sound FILE      Sound file played with -player on each notification.
                   An empty value disables the sound
                   (default: {}).

Environment:
  OPENCODE_NOTIFY_QUEUE  Queue directory (default: ~/.local/state/opencode-notify/pending)
"#,
        desktop::DEFAULT_PLAYER,
        desktop::DEFAULT_SOUND_FILE
    )
    .ok();
    out.flush().ok();
}

// TODO: running `consume` once per terminal breaks the one-consumer rule.
// Options being weighed: allow multiple consumers per desktop (each one
// closes only what it displayed and the local session-registry would need
// to live somewhere shared), or coordinate via a lockfile so exactly one
// consume process survives restart storms.
