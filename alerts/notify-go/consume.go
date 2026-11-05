package main

import (
	"bufio"
	"context"
	"encoding/json"
	"errors"
	"flag"
	"fmt"
	"io"
	"os"
	"os/exec"
	"os/signal"
	"path/filepath"
	"strings"
	"syscall"
	"time"
)

func consume(args []string) error {
	fs := flag.NewFlagSet("consume", flag.ContinueOnError)
	host := fs.String("host", "", "SSH host alias")
	remoteBin := fs.String("remote-bin", "opencode-notify", "remote executable")
	queue := fs.String("queue", "", "remote queue directory, forwarded to serve")
	notifySend := fs.String("notify-send", "notify-send", "local notify-send executable")
	busctl := fs.String("busctl", "busctl", "local busctl executable, used to close notifications")
	player := fs.String("player", defaultPlayer, "sound player command; words are split on spaces, the sound file is appended as the last argument; empty disables sound")
	sound := fs.String("sound", defaultSoundFile, "sound file played on each notification; empty disables sound")
	if err := fs.Parse(args); err != nil {
		return err
	}
	if *host == "" {
		return errors.New("consume requires -host")
	}

	soundFile, err := expandHome(*sound)
	if err != nil {
		return fmt.Errorf("resolve sound file: %w", err)
	}
	run := execCommander{}
	soundCfg := newSoundPlayer(run, *player, soundFile)
	notifier := newDesktopNotifier(run, *notifySend, *busctl, os.Stderr)

	ctx, stop := signal.NotifyContext(
		signalContext(),
		os.Interrupt,
		syscall.SIGTERM,
	)
	defer stop()

	fmt.Fprintf(os.Stderr, "Watching notifications from %s\n", *host)

	for {
		if ctx.Err() != nil {
			return nil
		}

		err := consumeSession(ctx, *host, *remoteBin, *queue, notifier, soundCfg)
		if ctx.Err() != nil {
			return nil
		}
		if err != nil {
			fmt.Fprintf(os.Stderr, "Connection ended: %v\n", err)
		}

		fmt.Fprintln(os.Stderr, "Reconnecting in 3 seconds...")
		select {
		case <-time.After(3 * time.Second):
		case <-ctx.Done():
			return nil
		}
	}
}

// Kept separate so the consumer can be interrupted cleanly.
func signalContext() context.Context {
	return context.Background()
}

func consumeSession(ctx context.Context, host, remoteBin, queue string, notifier *desktopNotifier, sound *soundPlayer) error {
	remoteCommand := "exec " + remoteQuote(remoteBin) + " serve"
	if queue != "" {
		remoteCommand += " -queue " + remoteQuote(queue)
	}
	cmd := exec.CommandContext(ctx, "ssh", "-T", host, remoteCommand)

	stdout, err := cmd.StdoutPipe()
	if err != nil {
		return err
	}
	stdin, err := cmd.StdinPipe()
	if err != nil {
		return err
	}
	cmd.Stderr = os.Stderr

	if err := cmd.Start(); err != nil {
		return err
	}

	err = consumeStream(ctx, stdout, stdin, notifier, sound, os.Stderr)

	// Closing stdin tells the remote serve the consumer is going away.
	_ = stdin.Close()
	waitErr := cmd.Wait()

	if err != nil {
		return err
	}
	if ctx.Err() != nil {
		return nil
	}
	return waitErr
}

// consumeStream is consumeSession's testable core. It reads encoded messages
// from in — notifications to display and close requests — handles each
// against the notifier and the sound player, and ACKs every handled message
// to out. An unhandled message returns an error without an ACK, so a
// reconnecting consumer is offered it again.
func consumeStream(ctx context.Context, in io.Reader, out io.Writer, notifier *desktopNotifier, sound *soundPlayer, stderr io.Writer) error {
	ackEncoder := json.NewEncoder(out)
	scanner := bufio.NewScanner(in)
	scanner.Buffer(make([]byte, 4096), 1024*1024)

	var sessionErr error
	for scanner.Scan() {
		var m Message
		if err := json.Unmarshal(scanner.Bytes(), &m); err != nil {
			sessionErr = fmt.Errorf("invalid message from remote: %w", err)
			break
		}
		if m.ID == "" {
			sessionErr = errors.New("message from remote without an ID")
			break
		}

		switch m.Type {
		case typeClose:
			notifier.closeSession(ctx, m.Session)

		case typeNotification, "":
			// "" : peer or queue file written before Type existed.
			// Do not ACK unless the notification is displayed. If it
			// fails, reconnecting causes the remote queue to offer this
			// item again.
			if err := notifier.display(ctx, m); err != nil {
				sessionErr = err
			} else if err := sound.play(ctx); err != nil {
				// Sound failures only warn. The notification is
				// already displayed and must still be ACKed, or the
				// remote would redeliver it.
				fmt.Fprintf(stderr, "opencode-notify: sound playback failed: %v\n", err)
			}

		default:
			sessionErr = fmt.Errorf("message from remote with unknown type %q", m.Type)
		}
		if sessionErr != nil {
			break
		}

		if err := ackEncoder.Encode(Ack{ID: m.ID}); err != nil {
			sessionErr = fmt.Errorf("send ACK: %w", err)
			break
		}
	}
	if err := scanner.Err(); err != nil && sessionErr == nil {
		sessionErr = err
	}
	return sessionErr
}

func shellQuote(s string) string {
	return "'" + strings.ReplaceAll(s, "'", "'\\''") + "'"
}

// remoteQuote quotes a path for the remote command line. That command runs
// through the user's login shell on the remote machine, so a leading ~ stays
// unquoted and is expanded by that shell to the remote home directory; serve
// never receives an unexpanded ~ as a path.
func remoteQuote(path string) string {
	if strings.HasPrefix(path, "~") {
		return path
	}
	return shellQuote(path)
}

// expandHome resolves a leading ~ against the local user's home directory.
func expandHome(path string) (string, error) {
	if path != "~" && !strings.HasPrefix(path, "~/") {
		return path, nil
	}
	home, err := os.UserHomeDir()
	if err != nil {
		return "", err
	}
	if path == "~" {
		return home, nil
	}
	return filepath.Join(home, path[2:]), nil
}
