package main

import (
	"context"
	"fmt"
	"io"
	"os/exec"
	"strconv"
	"strings"
)

// commander runs external programs. Everything that touches notify-send,
// busctl, paplay or ssh goes through it, so tests can assert the exact
// commands built for those programs without executing any of them.
type commander interface {
	// Output runs the program and returns its standard output.
	Output(ctx context.Context, name string, args ...string) (string, error)
	// CombinedOutput runs the program and returns its standard output and
	// standard error.
	CombinedOutput(ctx context.Context, name string, args ...string) (string, error)
	// Start runs the program in the background and returns as soon as it
	// was started; it is not waited for.
	Start(ctx context.Context, name string, args ...string) error
}

// execCommander runs programs with os/exec.
type execCommander struct{}

func (execCommander) Output(ctx context.Context, name string, args ...string) (string, error) {
	out, err := exec.CommandContext(ctx, name, args...).Output()
	return string(out), err
}

func (execCommander) CombinedOutput(ctx context.Context, name string, args ...string) (string, error) {
	out, err := exec.CommandContext(ctx, name, args...).CombinedOutput()
	return string(out), err
}

func (execCommander) Start(ctx context.Context, name string, args ...string) error {
	cmd := exec.CommandContext(ctx, name, args...)
	if err := cmd.Start(); err != nil {
		return err
	}
	go func() { _ = cmd.Wait() }()
	return nil
}

// desktopNotifier displays notifications and closes them again later. It
// remembers the notification-daemon IDs of everything it displayed for each
// OpenCode session, so a close request can dismiss them all. Daemon IDs and
// desktop notifications both survive a consumer reconnect, which is why the
// notifier is created once in consume, not once per SSH session.
type desktopNotifier struct {
	run        commander
	notifySend string    // notify-send executable, displays notifications
	busctl     string    // busctl executable, closes notifications over D-Bus
	stderr     io.Writer // warnings about unclosable or failed closes
	displayed  map[string][]uint32
}

func newDesktopNotifier(run commander, notifySend, busctl string, stderr io.Writer) *desktopNotifier {
	return &desktopNotifier{
		run:        run,
		notifySend: notifySend,
		busctl:     busctl,
		stderr:     stderr,
		displayed:  make(map[string][]uint32),
	}
}

// display shows a notification and records its daemon ID under the session
// that raised it. notify-send prints its ID with --print-id (libnotify 0.8+);
// older versions reject the flag before displaying anything, so fall back to
// a plain display that can never be closed rather than losing it.
func (n *desktopNotifier) display(ctx context.Context, m Message) error {
	out, err := n.run.Output(ctx, n.notifySend, "--print-id", m.Title, m.Message)
	if err != nil {
		fmt.Fprintf(n.stderr, "opencode-notify: notify-send --print-id failed: %v\n", err)
		return n.displayUnclosable(ctx, m)
	}
	daemonID, err := strconv.ParseUint(strings.TrimSpace(out), 10, 32)
	if err != nil {
		fmt.Fprintf(n.stderr, "opencode-notify: unexpected notify-send output %q: %v\n", out, err)
		return nil
	}
	if m.Session != "" {
		n.displayed[m.Session] = append(n.displayed[m.Session], uint32(daemonID))
	}
	return nil
}

// displayUnclosable shows a notification without capturing its ID. Such a
// notification still displays and must still be ACKed, or the remote would
// redeliver it.
func (n *desktopNotifier) displayUnclosable(ctx context.Context, m Message) error {
	output, err := n.run.CombinedOutput(ctx, n.notifySend, m.Title, m.Message)
	if err != nil {
		return fmt.Errorf("notify-send failed: %w: %s", err, strings.TrimSpace(output))
	}
	return nil
}

// closeSession dismisses every notification the session still has on screen
// with the freedesktop CloseNotification D-Bus call. Failures only warn and
// never block the ACK: the notification may already be gone, and a close
// request that is not ACKed would be redelivered forever.
func (n *desktopNotifier) closeSession(ctx context.Context, session string) {
	ids := n.displayed[session]
	delete(n.displayed, session)
	for _, id := range ids {
		out, err := n.run.CombinedOutput(ctx, n.busctl, "--user", "call",
			"org.freedesktop.Notifications",
			"/org/freedesktop/Notifications",
			"org.freedesktop.Notifications",
			"CloseNotification", "u", strconv.FormatUint(uint64(id), 10),
		)
		if err != nil {
			fmt.Fprintf(n.stderr, "opencode-notify: close notification %d: %v: %s\n",
				id, err, strings.TrimSpace(out))
		}
	}
}

const (
	defaultPlayer    = "paplay"
	defaultSoundFile = "/usr/share/sounds/freedesktop/stereo/message-new-instant.oga"
)

// soundPlayer plays a sound file with a configurable external player command.
// An empty player command or an empty sound file disables playback.
type soundPlayer struct {
	run  commander
	bin  string   // player executable; "" disables sound
	args []string // fixed arguments before the sound file
	file string   // sound file passed as the last argument
}

func newSoundPlayer(run commander, playerSpec, file string) *soundPlayer {
	fields := strings.Fields(playerSpec)
	if len(fields) == 0 {
		return &soundPlayer{run: run, file: file}
	}
	return &soundPlayer{run: run, bin: fields[0], args: fields[1:], file: file}
}

func (p *soundPlayer) enabled() bool {
	return p != nil && p.bin != "" && p.file != ""
}

// play starts the player in the background and returns as soon as the command
// was started. The sound never blocks the notification loop, and its process
// is reaped by the commander so no zombies accumulate.
func (p *soundPlayer) play(ctx context.Context) error {
	if !p.enabled() {
		return nil
	}
	return p.run.Start(ctx, p.bin, append(append([]string{}, p.args...), p.file)...)
}
