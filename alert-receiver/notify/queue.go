package main

import (
	"crypto/rand"
	"encoding/hex"
	"encoding/json"
	"errors"
	"flag"
	"os"
	"path/filepath"
	"strings"
	"time"
)

// The two kinds of message serve forwards to the consumer. Queue files
// written before Type existed have no Type field; peers treat those as
// notifications.
const (
	typeNotification = "notification"
	typeClose        = "close"
)

// Message is one JSON line on the serve stream: either a notification to
// display or a close request for everything a session still has on screen.
// Both live as files in the queue and share the ACK machinery, so delivery
// stays at-least-once for both.
type Message struct {
	Type    string `json:"type"` // typeNotification or typeClose
	ID      string `json:"id"`
	Session string `json:"session,omitempty"` // OpenCode session that raised the message; the close key
	// SessionTitle is display-only: the human-readable name of that session
	// at enqueue time. It is never matched against — titles can be renamed
	// and are not unique — so the close key stays Session.
	SessionTitle string    `json:"sessionTitle,omitempty"`
	Title        string    `json:"title,omitempty"`
	Message      string    `json:"message,omitempty"`
	Created      time.Time `json:"created"`
}

type Ack struct {
	ID string `json:"id"`
}

func queueDir() (string, error) {
	if dir := os.Getenv("OPENCODE_NOTIFY_QUEUE"); dir != "" {
		return dir, nil
	}
	home, err := os.UserHomeDir()
	if err != nil {
		return "", err
	}
	return filepath.Join(home, ".local", "state", "opencode-notify", "pending"), nil
}

func ensureQueue(dir string) error {
	return os.MkdirAll(dir, 0700)
}

func newID() (string, error) {
	var b [16]byte
	if _, err := rand.Read(b[:]); err != nil {
		return "", err
	}
	return hex.EncodeToString(b[:]), nil
}

// writeQueueFile writes a complete JSON file and then atomically renames it
// into the queue. serve can therefore never read a partially written message,
// and concurrent producers (several TUIs, the server plugin) cannot corrupt
// each other's files.
func writeQueueFile(dir string, m Message) error {
	tmp, err := os.CreateTemp(dir, ".tmp-*")
	if err != nil {
		return err
	}
	tmpName := tmp.Name()
	defer os.Remove(tmpName)

	if err := tmp.Chmod(0600); err != nil {
		tmp.Close()
		return err
	}
	if err := json.NewEncoder(tmp).Encode(m); err != nil {
		tmp.Close()
		return err
	}
	if err := tmp.Sync(); err != nil {
		tmp.Close()
		return err
	}
	if err := tmp.Close(); err != nil {
		return err
	}

	return os.Rename(tmpName, filepath.Join(dir, m.ID+".json"))
}

// enqueue adds a notification to the durable queue. The optional session
// records which OpenCode session raised it, so close can dismiss it later.
// The optional session title is display-only metadata the caller resolves;
// enqueue itself cannot look up OpenCode sessions.
func enqueue(args []string) error {
	fs := flag.NewFlagSet("enqueue", flag.ContinueOnError)
	session := fs.String("session", "", "OpenCode session the notification belongs to; lets close dismiss it")
	sessionTitle := fs.String("session-title", "", "title of that session, shown on screen; display-only")
	if err := fs.Parse(args); err != nil {
		return err
	}
	if fs.NArg() != 2 {
		return errors.New("enqueue requires TITLE and MESSAGE")
	}

	dir, err := queueDir()
	if err != nil {
		return err
	}
	if err := ensureQueue(dir); err != nil {
		return err
	}

	id, err := newID()
	if err != nil {
		return err
	}

	return writeQueueFile(dir, Message{
		Type:         typeNotification,
		ID:           id,
		Session:      *session,
		SessionTitle: *sessionTitle,
		Title:        fs.Arg(0),
		Message:      fs.Arg(1),
		Created:      time.Now().UTC(),
	})
}

// closeNotifications handles a session the user has come back to. Queued
// notifications are removed so they never display, and a close message is
// enqueued so the consumer closes whatever it already displayed. Multiple
// producers may close the same session concurrently: removals and the close
// message are each idempotent or no-ops on the consumer.
func closeNotifications(args []string) error {
	fs := flag.NewFlagSet("close", flag.ContinueOnError)
	session := fs.String("session", "", "OpenCode session whose notifications to dismiss")
	if err := fs.Parse(args); err != nil {
		return err
	}
	if *session == "" {
		return errors.New("close requires -session")
	}

	dir, err := queueDir()
	if err != nil {
		return err
	}
	if err := ensureQueue(dir); err != nil {
		return err
	}

	if err := removeQueuedNotifications(dir, *session); err != nil {
		return err
	}

	id, err := newID()
	if err != nil {
		return err
	}
	return writeQueueFile(dir, Message{
		Type:    typeClose,
		ID:      id,
		Session: *session,
		Created: time.Now().UTC(),
	})
}

// removeQueuedNotifications deletes every queued notification file for the
// session. Files that fail to parse are left alone: they are serve's to
// report, not close's to destroy.
func removeQueuedNotifications(dir, session string) error {
	entries, err := os.ReadDir(dir)
	if err != nil {
		return err
	}
	for _, entry := range entries {
		if entry.IsDir() || !strings.HasSuffix(entry.Name(), ".json") {
			continue
		}
		path := filepath.Join(dir, entry.Name())
		data, err := os.ReadFile(path)
		if err != nil {
			if os.IsNotExist(err) {
				continue
			}
			return err
		}
		var m Message
		if err := json.Unmarshal(data, &m); err != nil {
			continue
		}
		if m.Type == typeNotification && m.Session == session {
			if err := os.Remove(path); err != nil && !os.IsNotExist(err) {
				return err
			}
		}
	}
	return nil
}
