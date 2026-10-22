package main

import (
	"encoding/json"
	"os"
	"path/filepath"
	"testing"
	"time"
)

// testQueueDir points the queue at a fresh temporary directory for the test
// and creates it, since the helpers here write queue files directly.
func testQueueDir(t *testing.T) string {
	t.Helper()
	dir := filepath.Join(t.TempDir(), "queue")
	t.Setenv("OPENCODE_NOTIFY_QUEUE", dir)
	if err := os.MkdirAll(dir, 0700); err != nil {
		t.Fatalf("create %s: %v", dir, err)
	}
	return dir
}

func timeNowUTC() time.Time {
	return time.Now().UTC()
}

func writeFile(t *testing.T, dir, name string, data []byte) string {
	t.Helper()
	path := filepath.Join(dir, name)
	if err := os.WriteFile(path, data, 0600); err != nil {
		t.Fatalf("write %s: %v", name, err)
	}
	return path
}

func readMessage(t *testing.T, path string) Message {
	t.Helper()
	data, err := os.ReadFile(path)
	if err != nil {
		t.Fatalf("read %s: %v", path, err)
	}
	var m Message
	if err := json.Unmarshal(data, &m); err != nil {
		t.Fatalf("parse %s: %v", path, err)
	}
	return m
}

func listMessages(t *testing.T, dir string) []Message {
	t.Helper()
	entries, err := os.ReadDir(dir)
	if err != nil {
		t.Fatalf("list %s: %v", dir, err)
	}
	var out []Message
	for _, e := range entries {
		if e.IsDir() || filepath.Ext(e.Name()) != ".json" {
			continue
		}
		out = append(out, readMessage(t, filepath.Join(dir, e.Name())))
	}
	return out
}

func TestEnqueueWritesNotification(t *testing.T) {
	dir := testQueueDir(t)

	if err := enqueue([]string{
		"-session", "ses_A", "-session-title", "Fix the login flow",
		"OpenCode", "A body",
	}); err != nil {
		t.Fatalf("enqueue: %v", err)
	}

	messages := listMessages(t, dir)
	if len(messages) != 1 {
		t.Fatalf("want 1 queued message, got %d", len(messages))
	}
	m := messages[0]
	if m.Type != typeNotification {
		t.Errorf("Type = %q", m.Type)
	}
	if m.ID == "" {
		t.Error("ID is empty")
	}
	if m.Session != "ses_A" {
		t.Errorf("Session = %q", m.Session)
	}
	if m.SessionTitle != "Fix the login flow" {
		t.Errorf("SessionTitle = %q", m.SessionTitle)
	}
	if m.Title != "OpenCode" || m.Message != "A body" {
		t.Errorf("Title/Message = %q/%q", m.Title, m.Message)
	}
	if m.Created.IsZero() {
		t.Error("Created is zero")
	}
}

func TestEnqueueWithoutSessionOmitsIt(t *testing.T) {
	dir := testQueueDir(t)

	if err := enqueue([]string{"OpenCode", "plain"}); err != nil {
		t.Fatalf("enqueue: %v", err)
	}

	m := listMessages(t, dir)[0]
	if m.Session != "" {
		t.Errorf("Session = %q, want empty", m.Session)
	}
	// The session keys are omitempty: a sessionless notification must not
	// claim either, so a close request can never match it by accident and
	// no display-only title leaks in.
	raw, err := os.ReadFile(filepath.Join(dir, m.ID+".json"))
	if err != nil {
		t.Fatalf("read raw: %v", err)
	}
	var generic map[string]any
	if err := json.Unmarshal(raw, &generic); err != nil {
		t.Fatalf("parse raw: %v", err)
	}
	for _, key := range []string{"session", "sessionTitle"} {
		if _, ok := generic[key]; ok {
			t.Errorf("%s key present for sessionless enqueue: %s", key, raw)
		}
	}
}

func TestEnqueueRequiresTitleAndMessage(t *testing.T) {
	testQueueDir(t)
	if err := enqueue([]string{"only one"}); err == nil {
		t.Fatal("enqueue with one argument should fail")
	}
	if err := enqueue(nil); err == nil {
		t.Fatal("enqueue without arguments should fail")
	}
}

func TestCloseRemovesQueuedNotificationsAndQueuesCloseRequest(t *testing.T) {
	dir := testQueueDir(t)
	for _, args := range [][]string{
		{"-session", "ses_A", "t1", "m1"},
		{"-session", "ses_A", "t2", "m2"},
		{"-session", "ses_B", "t3", "m3"},
		{"-session", "ses_A", "t4", "m4"},
	} {
		if err := enqueue(args); err != nil {
			t.Fatalf("enqueue %v: %v", args, err)
		}
	}

	if err := closeNotifications([]string{"-session", "ses_A"}); err != nil {
		t.Fatalf("close: %v", err)
	}

	var notifications, closes int
	for _, m := range listMessages(t, dir) {
		switch m.Type {
		case typeNotification:
			notifications++
			if m.Session == "ses_A" {
				t.Errorf("queued notification for ses_A survived close: %s", m.Title)
			}
		case typeClose:
			closes++
			if m.Session != "ses_A" {
				t.Errorf("close request Session = %q", m.Session)
			}
		default:
			t.Errorf("unexpected message type %q", m.Type)
		}
	}
	if notifications != 1 {
		t.Errorf("want only ses_B's notification to remain, got %d", notifications)
	}
	if closes != 1 {
		t.Errorf("want 1 close request, got %d", closes)
	}
}

func TestCloseRequiresSession(t *testing.T) {
	testQueueDir(t)
	if err := closeNotifications(nil); err == nil {
		t.Fatal("close without -session should fail")
	}
}

func TestRemoveQueuedNotificationsKeepsOtherFiles(t *testing.T) {
	dir := testQueueDir(t)

	// A malformed file and a close request for the same session must both
	// survive: removeQueuedNotifications only deletes displayable
	// notifications of that session.
	writeFile(t, dir, "bad.json", []byte("not json"))
	if err := writeQueueFile(dir, Message{
		Type: typeClose, ID: "close1", Session: "ses_A", Created: timeNowUTC(),
	}); err != nil {
		t.Fatal(err)
	}

	if err := removeQueuedNotifications(dir, "ses_A"); err != nil {
		t.Fatalf("remove: %v", err)
	}

	for _, name := range []string{"bad.json", "close1.json"} {
		if _, err := os.Stat(filepath.Join(dir, name)); err != nil {
			t.Errorf("%s should have survived: %v", name, err)
		}
	}
}
