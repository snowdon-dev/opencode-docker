package main

import (
	"bytes"
	"context"
	"encoding/json"
	"errors"
	"io"
	"strings"
	"testing"
)

// runConsumeStream feeds src through consumeStream with a recording
// commander, so tests can assert the exact commands built for notify-send,
// busctl and paplay without executing any of them. prepare can seed the
// notifier's displayed map and the commander's canned behaviour before the
// stream runs.
func runConsumeStream(t *testing.T, src string, prepare func(notifier *desktopNotifier, run *recordingCommander)) (run *recordingCommander, acks, stderr string, err error) {
	t.Helper()
	run = &recordingCommander{}
	notifier := newDesktopNotifier(run, "notify-send", "busctl", io.Discard)
	sound := newSoundPlayer(run, "paplay", "b.oga")
	if prepare != nil {
		prepare(notifier, run)
	}
	out := &bytes.Buffer{}
	errs := &bytes.Buffer{}
	err = consumeStream(context.Background(), strings.NewReader(src), out, notifier, sound, errs)
	return run, out.String(), errs.String(), err
}

func messageLine(t *testing.T, m Message) string {
	t.Helper()
	data, err := json.Marshal(m)
	if err != nil {
		t.Fatal(err)
	}
	return string(data) + "\n"
}

func TestConsumeStreamDisplaysNotificationAndAcks(t *testing.T) {
	src := messageLine(t, Message{
		Type: typeNotification, ID: "n1", Session: "ses_A", Title: "OpenCode", Message: "done",
	})

	run, acks, _, err := runConsumeStream(t, src, func(_ *desktopNotifier, run *recordingCommander) {
		run.stdout = map[string]string{"notify-send": "77\n"}
	})
	if err != nil {
		t.Fatalf("consumeStream: %v", err)
	}

	// The ACK follows the display, never the other way around: without it a
	// failed display would redeliver forever.
	if acks != `{"id":"n1"}`+"\n" {
		t.Errorf("ACKs = %q", acks)
	}
	display := run.callsTo("Output", "notify-send")
	if len(display) != 1 || len(display[0].args) != 3 || display[0].args[0] != "--print-id" {
		t.Errorf("notify-send args = %v", display)
	}
	sound := run.callsTo("Start", "paplay")
	if len(sound) != 1 || len(sound[0].args) != 1 || sound[0].args[0] != "b.oga" {
		t.Errorf("paplay args = %v", sound)
	}
}

func TestConsumeStreamRecordsDaemonIDForClose(t *testing.T) {
	src := messageLine(t, Message{
		Type: typeNotification, ID: "n1", Session: "ses_A", Title: "t", Message: "m",
	})

	var notifier *desktopNotifier
	_, acks, _, err := runConsumeStream(t, src, func(n *desktopNotifier, run *recordingCommander) {
		notifier = n
		run.stdout = map[string]string{"notify-send": "9\n"}
	})
	if err != nil {
		t.Fatalf("consumeStream: %v", err)
	}
	if acks != `{"id":"n1"}`+"\n" {
		t.Errorf("ACKs = %q", acks)
	}
	if got := notifier.displayed["ses_A"]; len(got) != 1 || got[0] != 9 {
		t.Errorf("displayed ses_A = %v, want [9]", got)
	}
}

func TestConsumeStreamClosesSessionAndAcks(t *testing.T) {
	src := messageLine(t, Message{Type: typeClose, ID: "c1", Session: "ses_A"})

	run, acks, _, err := runConsumeStream(t, src, func(n *desktopNotifier, _ *recordingCommander) {
		n.displayed["ses_A"] = []uint32{7}
	})
	if err != nil {
		t.Fatalf("consumeStream: %v", err)
	}

	// A close request is ACKed regardless of how the shutdown went: the
	// notification may already be gone, and an un-ACKed close would be
	// redelivered forever.
	if acks != `{"id":"c1"}`+"\n" {
		t.Errorf("ACKs = %q", acks)
	}
	calls := run.callsTo("CombinedOutput", "busctl")
	if len(calls) != 1 || len(calls[0].args) != 8 ||
		calls[0].args[6] != "u" || calls[0].args[7] != "7" {
		t.Errorf("busctl args = %v", calls)
	}
}

func TestConsumeStreamAcceptsLegacyTypelessMessage(t *testing.T) {
	// A peer or queue file written before Type existed has none; it is a
	// notification.
	src := `{"id":"old1","session":"ses_L","title":"t","message":"m"}` + "\n"

	_, acks, stderr, err := runConsumeStream(t, src, func(_ *desktopNotifier, run *recordingCommander) {
		run.stdout = map[string]string{"notify-send": "5\n"}
	})
	if err != nil {
		t.Fatalf("consumeStream: %v", err)
	}
	if acks != `{"id":"old1"}`+"\n" {
		t.Errorf("ACKs = %q", acks)
	}
	if strings.Contains(stderr, "failed") {
		t.Errorf("unexpected failure: %s", stderr)
	}
}

func TestConsumeStreamSoundFailureOnlyWarns(t *testing.T) {
	src := messageLine(t, Message{
		Type: typeNotification, ID: "n1", Session: "ses_A", Title: "t", Message: "m",
	})

	_, acks, stderr, err := runConsumeStream(t, src, func(_ *desktopNotifier, run *recordingCommander) {
		run.stdout = map[string]string{"notify-send": "5\n"}
		run.fail = map[string]error{"/paplay": errors.New("no pulseaudio")}
	})
	if err != nil {
		t.Fatalf("sound failure must not fail the stream: %v", err)
	}
	if acks != `{"id":"n1"}`+"\n" {
		t.Errorf("ACKs = %q, notification was displayed so it must be ACKed", acks)
	}
	if !strings.Contains(stderr, "sound playback failed") {
		t.Errorf("sound failure was not warned about: %s", stderr)
	}
}

func TestConsumeStreamDisplayFailureStopsWithoutAck(t *testing.T) {
	src := messageLine(t, Message{
		Type: typeNotification, ID: "n1", Session: "ses_A", Title: "t", Message: "m",
	})

	_, acks, _, err := runConsumeStream(t, src, func(_ *desktopNotifier, run *recordingCommander) {
		run.fail = map[string]error{"/notify-send": errors.New("no notification daemon")}
	})
	// Both the --print-id attempt and the plain fallback fail: the error
	// must propagate without an ACK, so a reconnecting consumer is offered
	// the message again.
	if err == nil || !strings.Contains(err.Error(), "notify-send failed") {
		t.Fatalf("want display failure, got %v", err)
	}
	if acks != "" {
		t.Errorf("a failed display must not be ACKed, got %q", acks)
	}
}

func TestConsumeStreamRejectsUnknownType(t *testing.T) {
	src := messageLine(t, Message{Type: "weird", ID: "u1"})
	if _, _, _, err := runConsumeStream(t, src, nil); err == nil ||
		!strings.Contains(err.Error(), "unknown type") {
		t.Fatalf("want unknown type error, got %v", err)
	}
}

func TestConsumeStreamRejectsMessageWithoutID(t *testing.T) {
	src := messageLine(t, Message{Type: typeNotification, Title: "t"})
	if _, _, _, err := runConsumeStream(t, src, nil); err == nil ||
		!strings.Contains(err.Error(), "without an ID") {
		t.Fatalf("want missing ID error, got %v", err)
	}
}

func TestConsumeStreamRejectsInvalidJson(t *testing.T) {
	if _, _, _, err := runConsumeStream(t, "garbage\n", nil); err == nil ||
		!strings.Contains(err.Error(), "invalid message") {
		t.Fatalf("want invalid message error, got %v", err)
	}
}
