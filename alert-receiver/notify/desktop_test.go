package main

import (
	"context"
	"errors"
	"io"
	"strings"
	"testing"
)

// recordingCommander is the test seam behind the commander interface: it
// records every command the code builds instead of running it, so tests can
// assert the exact notify-send, busctl and paplay command lines without
// executing libnotify, D-Bus or a sound player.
type recordingCommander struct {
	calls []recordedCommand
	// stdout by program name: canned output returned by Output.
	stdout map[string]string
	// fail by "method/program": simulated error exit for one method of one
	// program. Keyed per method so tests can make, for example, Output fail
	// while CombinedOutput succeeds.
	fail map[string]error
}

type recordedCommand struct {
	method string // "Output", "CombinedOutput" or "Start"
	name   string
	args   []string
}

func (r *recordingCommander) record(method, name string, args []string) (string, error) {
	r.calls = append(r.calls, recordedCommand{method: method, name: name, args: args})
	if err, ok := r.fail[method+"/"+name]; ok {
		return "", err
	}
	if err, ok := r.fail["/"+name]; ok {
		return "", err
	}
	return r.stdout[name], nil
}

func (r *recordingCommander) Output(ctx context.Context, name string, args ...string) (string, error) {
	return r.record("Output", name, args)
}

func (r *recordingCommander) CombinedOutput(ctx context.Context, name string, args ...string) (string, error) {
	return r.record("CombinedOutput", name, args)
}

func (r *recordingCommander) Start(ctx context.Context, name string, args ...string) error {
	_, err := r.record("Start", name, args)
	return err
}

func (r *recordingCommander) callsTo(method, name string) []recordedCommand {
	var out []recordedCommand
	for _, c := range r.calls {
		if c.method == method && c.name == name {
			out = append(out, c)
		}
	}
	return out
}

func testNotifier(t *testing.T, run commander) *desktopNotifier {
	t.Helper()
	return newDesktopNotifier(run, "notify-send", "busctl", io.Discard)
}

func TestDisplayBuildsPrintIDCommandAndRecordsDaemonID(t *testing.T) {
	run := &recordingCommander{stdout: map[string]string{"notify-send": "42\n"}}
	notifier := testNotifier(t, run)

	err := notifier.display(context.Background(), Message{
		ID: "n1", Session: "ses_A", Title: "OpenCode", Message: "done",
	})
	if err != nil {
		t.Fatalf("display: %v", err)
	}

	calls := run.callsTo("Output", "notify-send")
	if len(calls) != 1 {
		t.Fatalf("want 1 notify-send Output call, got %d", len(calls))
	}
	want := []string{"--print-id", "OpenCode", "done"}
	for i, a := range want {
		if calls[0].args[i] != a {
			t.Errorf("arg %d = %q, want %q", i, calls[0].args[i], a)
		}
	}
	if got := notifier.displayed["ses_A"]; len(got) != 1 || got[0] != 42 {
		t.Errorf("displayed ses_A = %v, want [42]", got)
	}
}

func TestDisplayFallsBackToUnclosableDisplay(t *testing.T) {
	run := &recordingCommander{
		// Only Output fails (notify-send ≥0.8 missing): the plain
		// CombinedOutput fallback must still succeed.
		fail: map[string]error{"Output/notify-send": errors.New("unknown option --print-id")},
	}
	notifier := testNotifier(t, run)

	if err := notifier.display(context.Background(), Message{
		ID: "n1", Session: "ses_A", Title: "OpenCode", Message: "done",
	}); err != nil {
		t.Fatalf("display should recover with a plain display: %v", err)
	}

	if calls := run.callsTo("CombinedOutput", "notify-send"); len(calls) != 1 {
		t.Fatalf("want 1 fallback CombinedOutput call, got %d", len(calls))
	} else if len(calls[0].args) != 2 || calls[0].args[0] != "OpenCode" {
		t.Errorf("fallback args = %v", calls[0].args)
	}
	if len(notifier.displayed["ses_A"]) != 0 {
		t.Errorf("unclosable display must not be recorded: %v", notifier.displayed)
	}
}

func TestDisplayFailsWhenNothingDisplays(t *testing.T) {
	run := &recordingCommander{
		fail: map[string]error{"/notify-send": errors.New("no notification daemon")},
	}
	notifier := testNotifier(t, run)

	err := notifier.display(context.Background(), Message{
		ID: "n1", Session: "ses_A", Title: "OpenCode", Message: "done",
	})
	// Both the --print-id attempt and the plain fallback fail: the error
	// must propagate so the message is not ACKed and is redelivered.
	if err == nil || !strings.Contains(err.Error(), "notify-send failed") {
		t.Fatalf("want display failure, got %v", err)
	}
}

func TestDisplayIgnoresUnparsableID(t *testing.T) {
	run := &recordingCommander{stdout: map[string]string{"notify-send": "unasigned\n"}}
	notifier := testNotifier(t, run)

	if err := notifier.display(context.Background(), Message{
		ID: "n1", Session: "ses_A", Title: "OpenCode", Message: "done",
	}); err != nil {
		t.Fatalf("display should keep the ACK flowing on a bad ID: %v", err)
	}
	if len(notifier.displayed["ses_A"]) != 0 {
		t.Errorf("unparsable ID must not be recorded: %v", notifier.displayed)
	}
}

func TestDisplayWithoutSessionIsNotRecorded(t *testing.T) {
	run := &recordingCommander{stdout: map[string]string{"notify-send": "1\n"}}
	notifier := testNotifier(t, run)

	if err := notifier.display(context.Background(), Message{
		ID: "n1", Title: "OpenCode", Message: "done",
	}); err != nil {
		t.Fatalf("display: %v", err)
	}
	if len(notifier.displayed) != 0 {
		t.Errorf("sessionless display must not be recorded: %v", notifier.displayed)
	}
}

func TestCloseSessionClosesEachDaemonID(t *testing.T) {
	run := &recordingCommander{}
	notifier := testNotifier(t, run)
	notifier.displayed["ses_A"] = []uint32{17, 18}

	notifier.closeSession(context.Background(), "ses_A")

	calls := run.callsTo("CombinedOutput", "busctl")
	if len(calls) != 2 {
		t.Fatalf("want 2 busctl calls, got %d", len(calls))
	}
	for i, wantID := range []string{"17", "18"} {
		args := calls[i].args
		want := []string{
			"--user", "call",
			"org.freedesktop.Notifications",
			"/org/freedesktop/Notifications",
			"org.freedesktop.Notifications",
			"CloseNotification", "u", wantID,
		}
		if len(args) != len(want) {
			t.Fatalf("call %d args = %v, want %v", i, args, want)
		}
		for j := range want {
			if args[j] != want[j] {
				t.Errorf("call %d arg %d = %q, want %q", i, j, args[j], want[j])
			}
		}
	}
	if len(notifier.displayed["ses_A"]) != 0 {
		t.Errorf("closed session must be forgotten: %v", notifier.displayed)
	}
}

func TestCloseUnknownSessionDoesNothing(t *testing.T) {
	run := &recordingCommander{}
	notifier := testNotifier(t, run)

	notifier.closeSession(context.Background(), "never_notified")

	if len(run.calls) != 0 {
		t.Errorf("unexpected calls: %v", run.calls)
	}
}

func TestSoundPlayerBuildsExactCommand(t *testing.T) {
	run := &recordingCommander{}
	player := newSoundPlayer(run, "ffplay -nodisp -autoexit", "a.oga")

	if err := player.play(context.Background()); err != nil {
		t.Fatalf("play: %v", err)
	}
	calls := run.callsTo("Start", "ffplay")
	if len(calls) != 1 {
		t.Fatalf("want 1 ffplay Start call, got %d", len(calls))
	}
	want := []string{"-nodisp", "-autoexit", "a.oga"}
	if len(calls[0].args) != len(want) {
		t.Fatalf("args = %v, want %v", calls[0].args, want)
	}
	for i := range want {
		if calls[0].args[i] != want[i] {
			t.Errorf("arg %d = %q, want %q", i, calls[0].args[i], want[i])
		}
	}
}

func TestSoundPlayerWithoutPlayerOrFileIsDisabled(t *testing.T) {
	run := &recordingCommander{}
	if p := newSoundPlayer(run, "", "a.oga"); p.play(context.Background()) != nil || len(run.calls) != 0 {
		t.Errorf("empty player spec should disable sound, calls = %v", run.calls)
	}
	if p := newSoundPlayer(run, "paplay", ""); p.play(context.Background()) != nil || len(run.calls) != 0 {
		t.Errorf("empty sound file should disable sound, calls = %v", run.calls)
	}
}
