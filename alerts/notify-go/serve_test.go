package main

import (
	"bytes"
	"encoding/json"
	"io"
	"os"
	"path/filepath"
	"strings"
	"testing"
	"time"
)

// blockingReader returns EOF only after its channel is closed, so a test
// controls when serveStream stops reading ACKs.
type blockingReader struct{ ch chan struct{} }

func (r *blockingReader) Read([]byte) (int, error) {
	<-r.ch
	return 0, io.EOF
}

func serveTestDir(t *testing.T) string {
	t.Helper()
	dir := filepath.Join(t.TempDir(), "queue")
	if err := os.MkdirAll(dir, 0700); err != nil {
		t.Fatalf("create %s: %v", dir, err)
	}
	return dir
}

func waitFor(t *testing.T, timeout time.Duration, cond func() bool, what string) {
	t.Helper()
	deadline := time.Now().Add(timeout)
	for time.Now().Before(deadline) {
		if cond() {
			return
		}
		time.Sleep(10 * time.Millisecond)
	}
	t.Fatalf("%s did not happen within %v", what, timeout)
}

func readServeOutput(t *testing.T, out *bytes.Buffer) []Message {
	t.Helper()
	var messages []Message
	for _, line := range strings.Split(strings.TrimSpace(out.String()), "\n") {
		if line == "" {
			continue
		}
		var m Message
		if err := json.Unmarshal([]byte(line), &m); err != nil {
			t.Fatalf("parse serve output line %q: %v", line, err)
		}
		messages = append(messages, m)
	}
	return messages
}

func TestServeStreamDeliversPendingInOrder(t *testing.T) {
	dir := serveTestDir(t)
	for _, m := range []Message{
		{Type: typeNotification, ID: "b2", Session: "ses_A", Title: "second", Message: "m2"},
		{Type: typeClose, ID: "a1", Session: "ses_B"},
	} {
		if err := writeQueueFile(dir, m); err != nil {
			t.Fatal(err)
		}
	}

	out := &bytes.Buffer{}
	err := serveStream(dir, strings.NewReader(""), out, make(chan struct{}, 1), make(chan error, 1), io.Discard)
	if err != nil {
		t.Fatalf("serveStream: %v", err)
	}

	messages := readServeOutput(t, out)
	if len(messages) != 2 {
		t.Fatalf("want 2 delivered messages, got %d: %v", len(messages), messages)
	}
	// Files whose names sort first are delivered first, regardless of type:
	// the ACK machinery treats them uniformly. Nothing is removed without
	// an ACK.
	for i, want := range []string{"a1", "b2"} {
		if messages[i].ID != want {
			t.Errorf("message %d ID = %q, want %q", i, messages[i].ID, want)
		}
	}
	for _, id := range []string{"a1", "b2"} {
		if _, err := os.Stat(filepath.Join(dir, id+".json")); err != nil {
			t.Errorf("un-ACKed %s must survive: %v", id, err)
		}
	}
}

func TestServeStreamSkipsInvalidAndUnknownTypes(t *testing.T) {
	dir := serveTestDir(t)
	writeFile(t, dir, "bad.json", []byte("not json"))
	unknown, err := json.Marshal(Message{Type: "weird", ID: "u1"})
	if err != nil {
		t.Fatal(err)
	}
	writeFile(t, dir, "unknown.json", unknown)
	if err := writeQueueFile(dir, Message{
		Type: typeNotification, ID: "ok1", Title: "t", Message: "m", Created: timeNowUTC(),
	}); err != nil {
		t.Fatal(err)
	}

	out := &bytes.Buffer{}
	errs := &bytes.Buffer{}
	if err := serveStream(dir, strings.NewReader(""), out, make(chan struct{}, 1), make(chan error, 1), errs); err != nil {
		t.Fatalf("serveStream: %v", err)
	}

	if messages := readServeOutput(t, out); len(messages) != 1 || messages[0].ID != "ok1" {
		t.Fatalf("want only the valid notification, got %v", messages)
	}
	stderr := errs.String()
	if !strings.Contains(stderr, "Skipping invalid queue file") {
		t.Errorf("malformed file was not reported: %s", stderr)
	}
	if !strings.Contains(stderr, "unknown type") {
		t.Errorf("unknown type was not reported: %s", stderr)
	}
	// Skipped files are never destroyed, only reported.
	for _, name := range []string{"bad.json", "unknown.json"} {
		if _, err := os.Stat(filepath.Join(dir, name)); err != nil {
			t.Errorf("%s should have survived: %v", name, err)
		}
	}
}

func TestServeStreamAcksRemoveFiles(t *testing.T) {
	dir := serveTestDir(t)
	for _, id := range []string{"x1", "x2"} {
		if err := writeQueueFile(dir, Message{
			Type: typeNotification, ID: id, Title: "t", Message: "m", Created: timeNowUTC(),
		}); err != nil {
			t.Fatal(err)
		}
	}

	// The ACK reader reaches EOF immediately after both ACKs: this
	// exercises the disconnect drain, Processing must still happen before
	// serve returns.
	acks := `{"id":"x1"}
{"id":"x2"}
`
	out := &bytes.Buffer{}
	if err := serveStream(dir, strings.NewReader(acks), out, make(chan struct{}, 1), make(chan error, 1), io.Discard); err != nil {
		t.Fatalf("serveStream: %v", err)
	}

	entries, err := os.ReadDir(dir)
	if err != nil {
		t.Fatal(err)
	}
	if len(entries) != 0 {
		t.Errorf("ACKed files were not removed: %v", entries)
	}
}

func TestServeStreamRescansOnWake(t *testing.T) {
	dir := serveTestDir(t)
	if err := writeQueueFile(dir, Message{
		Type: typeNotification, ID: "f0", Title: "first", Message: "m", Created: timeNowUTC(),
	}); err != nil {
		t.Fatal(err)
	}

	wake := make(chan struct{}, 1)
	reader := &blockingReader{ch: make(chan struct{})}
	out := &bytes.Buffer{}
	done := make(chan error, 1)
	go func() {
		done <- serveStream(dir, reader, out, wake, make(chan error, 1), io.Discard)
	}()

	waitFor(t, 2*time.Second, func() bool {
		return strings.Contains(out.String(), `"f0"`)
	}, "initial delivery of f0")

	if err := writeQueueFile(dir, Message{
		Type: typeNotification, ID: "f1", Title: "second", Message: "m", Created: timeNowUTC(),
	}); err != nil {
		t.Fatal(err)
	}
	wake <- struct{}{}
	waitFor(t, 2*time.Second, func() bool {
		return strings.Contains(out.String(), `"f1"`)
	}, "rescanned delivery of f1")

	close(reader.ch)
	if err := <-done; err != nil {
		t.Fatalf("serveStream: %v", err)
	}
}

func TestServeStreamRejectsInvalidAck(t *testing.T) {
	dir := serveTestDir(t)
	err := serveStream(dir, strings.NewReader("not an ack\n"), &bytes.Buffer{},
		make(chan struct{}, 1), make(chan error, 1), io.Discard)
	if err == nil || !strings.Contains(err.Error(), "invalid ACK") {
		t.Fatalf("want invalid ACK error, got %v", err)
	}
}

func TestServeStreamIgnoresEmptyAck(t *testing.T) {
	dir := serveTestDir(t)
	if err := writeQueueFile(dir, Message{
		Type: typeNotification, ID: "k1", Title: "t", Message: "m", Created: timeNowUTC(),
	}); err != nil {
		t.Fatal(err)
	}

	// An ACK without an ID identifies nothing and must not remove a file.
	out := &bytes.Buffer{}
	if err := serveStream(dir, strings.NewReader(`{"id":""}`+"\n"), out,
		make(chan struct{}, 1), make(chan error, 1), io.Discard); err != nil {
		t.Fatalf("serveStream: %v", err)
	}
	if _, err := os.Stat(filepath.Join(dir, "k1.json")); err != nil {
		t.Errorf("k1.json should have survived an empty ACK: %v", err)
	}
}

func TestLockQueueAllowsOneHolder(t *testing.T) {
	dir := serveTestDir(t)

	unlock, err := lockQueue(dir)
	if err != nil {
		t.Fatalf("first lockQueue: %v", err)
	}

	if _, err := lockQueue(dir); err == nil {
		t.Fatal("second lockQueue must fail: only one consume listener is supported")
	}

	unlock()

	unlock2, err := lockQueue(dir)
	if err != nil {
		t.Fatalf("lockQueue after release: %v", err)
	}
	unlock2()
}
