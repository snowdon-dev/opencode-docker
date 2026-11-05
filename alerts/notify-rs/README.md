# OpenCode remote notifications

- [ ] Enable some command that finds the last notification and what tmux pane
  it came from. Then it could be used in tmux to goto last message

This project delivers notifications from a remote Debian machine to a local
Debian desktop over one persistent, outbound SSH connection.

The remote machine stores each notification as an individual JSON file. The
local consumer reads events from SSH stdout, displays them using `notify-send`,
then sends an acknowledgement (ACK) through the same SSH process's stdin. The
remote queue manager deletes the corresponding file after receiving the ACK.

## Requirements

**Both machines**
- Rust (`cargo`), to build the program.
- SSH access from the local machine to the remote machine.

**Local Debian desktop**
- `notify-send`, provided by `libnotify-bin`:

  ```sh
  sudo apt install libnotify-bin
  ```

  Version 0.8 or newer is needed for closing notifications. Older versions
  only display them; the consumer prints a warning and the notification
  behaves as before.
- `busctl`, provided by systemd, to close notifications. It is part of every
  normal Debian installation.
- A sound player, only if you want a notification sound. The default expects
  `paplay` (installed with `pulseaudio-utils`) and the freedesktop sound theme
  (`sound-theme-freedesktop`). Both are optional: the sound player, the sound
  file and the sound itself are configurable (see "Notification sound" below).

Run the consumer as your logged-in desktop user so it can access desktop
notifications.

## Layout

```text
alerts/
├── plugins/                      OpenCode plugins (JavaScript)
│   ├── opencode-notify.js        Server part: enqueues from session events
│   └── opencode-notify-tui.js    TUI part: same events plus terminal focus,
│                                 and it closes notifications on refocus
├── notify-go/                    Go package: all four commands
└── notify-rs/                    Rust package: all four commands (same flags,
    ├── Makefile                  same queue and stream format)
    └── README.md
```

If your OpenCode configuration loads these plugins by path, update it to the
new `plugins/` location after updating the repository.

## Build

Build for the current machine:

```sh
make build
```

Cross-compile Linux binaries for both architectures:

```sh
make build-all
```

Output:

```text
dist/
├── linux-amd64/opencode-notify
└── linux-arm64/opencode-notify
```

Build one architecture only:

```sh
make linux-amd64
make linux-arm64
```

`amd64` is the usual 64-bit Intel/AMD PC architecture. `arm64` is 64-bit ARM.
These targets produce Linux binaries.

Install the native build into `~/.local/bin`:

```sh
make install
```

## Install on the remote Debian machine

Copy the binary matching the remote machine's architecture. For example,
for an amd64 remote:

```sh
scp dist/linux-amd64/opencode-notify my-remote:opencode-notify
```

For an arm64 remote, use `dist/linux-arm64/opencode-notify` instead.

Then on the remote machine:

```sh
mkdir -p ~/.local/bin
install -m 755 ~/opencode-notify ~/.local/bin/opencode-notify
```

The remote executable path must match `REMOTE_BIN` when running `make consume`.

## Install on the local Debian machine

Build for the local machine and install:

```sh
make build
make install
```

## SSH configuration

On the local machine, add a host alias to `~/.ssh/config`:

```sshconfig
Host my-remote
    HostName remote.example.com
    User your-user
    ControlMaster auto
    ControlPath ~/.ssh/control-%C
    ControlPersist 10m
```

Test it:

```sh
ssh my-remote
```

SSH multiplexing is optional. If enabled, this notification SSH process can
reuse an existing SSH master connection, such as one used by your interactive
terminal. There is no reverse port forwarding and no listening port.

## Enqueue a notification (remote machine)

Run this on the remote machine, from the project directory:

```sh
make enqueue TITLE="OpenCode" MESSAGE="Task completed"
```

Or invoke the installed binary directly:

```sh
~/.local/bin/opencode-notify enqueue "OpenCode" "Task completed"
```

Pass `-session ID` to record which OpenCode session raised the notification.
The TUI plugin always does this; it is what allows the notification to be
closed again later (see the next section).

Pass `-session-title TEXT` to show the session's name on screen instead of
its raw ID. It is display-only metadata the caller resolves: `enqueue` cannot
look up OpenCode sessions, and `close` always keys on `-session ID`.

```sh
~/.local/bin/opencode-notify enqueue -session ses_123 -session-title "Fix login" "OpenCode" "Task completed"
```

Your OpenCode completion hook can invoke the same command. Each event is
written as a separate JSON file under:

```text
~/.local/state/opencode-notify/pending/
```

The queue directory is created automatically. It defaults to
`~/.local/state/opencode-notify/pending` and can be overridden with the
`OPENCODE_NOTIFY_QUEUE` environment variable.

## Close a notification

A notification enqueued with `-session ID` can be dismissed again for the
session that raised it:

```sh
~/.local/bin/opencode-notify close -session ses_123
```

`close` does two things. Notifications still waiting in the queue are removed,
so they are never displayed at all. A close request is enqueued for everything
the consumer already displayed; the consumer then dismisses those with the
freedesktop `CloseNotification` D-Bus call.

The TUI plugin runs `close` automatically. It records which sessions it
enqueued notifications for, and whenever such a session is on screen in a
focused terminal again — on refocusing the terminal, or on switching to the
session — it closes the notification. The server plugin cannot do this, since
only the TUI knows about terminal focus.

Notes:

- Tracking is per TUI instance. A notification enqueued by the server plugin
  or by a TUI that has since exited is not closed automatically; it expires
  like any other desktop notification.
- Desktop notifications normally vanish after a few seconds anyway, so most
  closes are for sessions that keep a notification on screen for longer.
- Only one consume listener is supported. `serve` takes an exclusive lock on
  the queue directory, and a second listener exits immediately with an error
  instead of double-delivering every notification.

## Consume notifications (local machine)

From the project directory on the local machine:

```sh
make consume HOST=my-remote
```

If the remote executable is installed at a different path:

```sh
make consume HOST=my-remote REMOTE_BIN=/home/your-user/.local/bin/opencode-notify
```

If the remote queue directory differs from the default:

```sh
make consume HOST=my-remote QUEUE=/home/your-user/state/pending
```

The consumer starts SSH and runs `serve` on the remote machine. It reads
notification events from SSH stdout. After `notify-send` succeeds, it sends
an ACK through SSH stdin. The remote queue manager deletes the matching JSON
file.

### Consume flags

`opencode-notify consume` takes these flags; `make consume` passes most of
them as Make variables:

| Flag | Make variable | Default | Meaning |
|---|---|---|---|
| `-host HOST` | `HOST` | — (required) | SSH host alias from `~/.ssh/config` |
| `-remote-bin PATH` | `REMOTE_BIN` | `~/.local/bin/opencode-notify` | Remote executable, launched on the remote machine by SSH |
| `-queue DIR` | `QUEUE` | `~/.local/state/opencode-notify/pending` | Remote queue directory, forwarded to `serve` |
| `-notify-send PATH` | — | `notify-send` | Local notification executable |
| `-busctl PATH` | — | `busctl` | Local `busctl` executable, used to close notifications |
| `-player CMD` | `PLAYER` | `paplay` | Sound player command, see below |
| `-sound FILE` | `SOUND` | see below | Sound file, see below; `SOUND=none` via make |

A leading `~` in `-remote-bin`, `-queue` and `-sound` expands to the home
directory of the machine the path is used on.

### Notification sound

Each notification plays a sound after it is displayed. The player, the sound
file and the sound itself are configurable with `consume` flags:

| Flag | Default | Meaning |
|---|---|---|
| `-player CMD` | `paplay` | Sound player command. Words are split on spaces and the sound file is appended as the last argument, so `-player "ffplay -nodisp -autoexit"` also works. An empty value disables the sound. |
| `-sound FILE` | `/usr/share/sounds/freedesktop/stereo/message-new-instant.oga` | Sound file played on each notification. An empty value disables the sound. |

Via `make consume`, the same settings are variables:

```sh
make consume HOST=my-remote
make consume HOST=my-remote PLAYER=mpv SOUND=/usr/share/sounds/freedesktop/stereo/complete.oga
make consume HOST=my-remote SOUND=none
```

A missing player or sound file only prints a warning; it never stops the
consumer or prevents the ACK.

The consumer reconnects after an SSH disconnect, retrying after three seconds.

## Run the consumer automatically at desktop login

A systemd user service is preferable to starting another consumer every time
you launch a GUI application.

Create `~/.config/systemd/user/opencode-notify.service` on the local machine:

```ini
[Unit]
Description=OpenCode remote notification consumer
After=graphical-session.target
Wants=graphical-session.target

[Service]
ExecStart=%h/.local/bin/opencode-notify consume -host my-remote -remote-bin %h/.local/bin/opencode-notify
Restart=always
RestartSec=5

[Install]
WantedBy=default.target
```

To configure the notification sound, add `-player CMD` and `-sound FILE` (or
`-sound ""` for silence) to the `ExecStart` line.

Enable it:

```sh
systemctl --user daemon-reload
systemctl --user enable --now opencode-notify.service
```

View logs:

```sh
journalctl --user -u opencode-notify.service -f
```

Stop and disable it:

```sh
systemctl --user disable --now opencode-notify.service
```

## Tests

```sh
make test
```

The unit tests live next to the code in this directory; run them with
`make test` (plus `make clippy` and `make fmt-check`).

Cross-building: `make build-all` produces statically linked Linux binaries
for amd64 and arm64 into `dist/` — they run on both musl and glibc systems.
glibc-linked builds are also available (`build-gnu-linux-{amd64,arm64}`) and
need a matching glibc toolchain for the target architecture; the static
builds do not.

The tests never run `notify-send`, `busctl`, `paplay` or `ssh`. Everything
that would execute a program goes through a small interface, and the tests
record the commands built against it and assert their exact shape: the
`--print-id` display and its fallback, the `CloseNotification` D-Bus call, the
sound player's arguments. Queue behaviour (enqueue, close, delivery order,
ACK removal, disconnect draining, the one-listener lock) and the consumer's
message handling (ACK ordering, malformed input, redelivery cases) are tested
against temporary directories and byte buffers.

## Make targets

| Target | Run it on | Purpose |
|---|---|---|
| `make build` | Either machine | Build for the current machine |
| `make build-all` | Either machine | Build static Linux amd64 and arm64 |
| `make linux-amd64` | Either machine | Static Linux amd64 build |
| `make linux-arm64` | Either machine | Static Linux arm64 build |
| `make install` | Either machine | Install native build |
| `make test` | Either machine | Run the unit tests |
| `make clippy` | Either machine | Lint with clippy |
| `make fmt-check` | Either machine | Fail when `rustfmt` would reformat sources |
| `make build-gnu-linux-{amd64,arm64}` | Matching toolchain | glibc-linked binaries |
| `make enqueue TITLE="..." MESSAGE="..."` | Remote | Add an event to the queue |
| `make consume HOST=my-remote` | Local | Start the SSH consumer (`REMOTE_BIN`, `QUEUE`, `PLAYER`, `SOUND` variables, see above) |
| `make clean` | Either machine | Remove generated binaries |

Run `make help` for a compact target list.

## Queue and delivery behavior

- Each notification or close request is stored in its own JSON file with a
  `type` field; files written before that field existed are treated as
  notifications.
- Sending an event does not delete it.
- The local consumer sends an ACK only after a notification is displayed or a
  close request is processed. A sound playback failure only prints a warning;
  the ACK is still sent.
- The remote queue manager deletes the file only after receiving the ACK.
- If SSH disconnects before the ACK arrives, the event remains queued for a
  later connection. ACKs that arrived before the disconnect are drained, so
  anything already displayed is not redelivered.
- Delivery is at-least-once, not exactly-once. If the notification is displayed
  but its ACK is lost, it may be displayed again after reconnecting.
- Close requests are safe to redeliver: closing a session with nothing on
  screen is a no-op.
- Invalid queue files are skipped, not automatically deleted; inspect and
  remove malformed files manually if any accumulate.

## Which machine runs which mode?

| Machine | Modes |
|---|---|
| Remote Debian | `enqueue` and `serve` |
| Local Debian | `consume` |

You do not start `serve` manually. The local consumer launches it over SSH.

