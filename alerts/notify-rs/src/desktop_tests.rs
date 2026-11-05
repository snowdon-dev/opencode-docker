use super::test_support::RecordingCommander;
use super::*;
use crate::queue::TYPE_NOTIFICATION;
use std::sync::Arc;

fn notifier_of(
    stdout: &[(&'static str, &'static str)],
    fail: &[(&'static str, &'static str)],
) -> (DesktopNotifier, Arc<RecordingCommander>) {
    let run = Arc::new(RecordingCommander::new(
        stdout.iter().copied(),
        fail.iter().copied(),
    ));
    (
        DesktopNotifier::new(
            run.clone() as Arc<dyn Commander>,
            "notify-send",
            "busctl",
            Box::new(io::sink()),
        ),
        run,
    )
}

fn display_message(session: &str) -> Message {
    Message {
        r#type: TYPE_NOTIFICATION.into(),
        id: "n1".into(),
        session: session.into(),
        title: "OpenCode".into(),
        message: "done".into(),
        ..Message::default()
    }
}

fn vec_string(v: &[&str]) -> Vec<String> {
    v.iter().map(|s| s.to_string()).collect()
}

#[test]
fn display_builds_print_id_command_and_records_daemon_id() {
    let (notifier, run) = notifier_of(&[("notify-send", "42\n")], &[]);

    notifier
        .display(&display_message("ses_A"))
        .expect("display");

    let calls = run.calls_to("output", "notify-send");
    assert_eq!(calls.len(), 1, "{calls:?}");
    assert_eq!(
        calls[0].args,
        vec_string(&["--print-id", "OpenCode", "done"])
    );
    assert_eq!(
        DesktopNotifier::displayed_for(&notifier, "ses_A"),
        vec![42],
        "displayed ses_A"
    );
}

#[test]
fn display_falls_back_to_unclosable_display() {
    let (notifier, run) = notifier_of(&[], &[("output/notify-send", "unknown option --print-id")]);

    notifier
        .display(&display_message("ses_A"))
        .expect("display should recover with a plain display");

    let calls = run.calls_to("combined_output", "notify-send");
    assert_eq!(calls.len(), 1, "{calls:?}");
    assert_eq!(calls[0].args, vec_string(&["OpenCode", "done"]));
    assert!(
        DesktopNotifier::displayed_for(&notifier, "ses_A").is_empty(),
        "unclosable display must not be recorded"
    );
}

#[test]
fn display_fails_when_nothing_displays() {
    let (notifier, _run) = notifier_of(&[], &[("/notify-send", "no notification daemon")]);

    let err = notifier
        .display(&display_message("ses_A"))
        .expect_err("want display failure");
    // Both the --print-id attempt and the plain fallback fail: the error
    // must propagate so the message is not ACKed and is redelivered.
    assert!(format!("{err:#}").contains("notify-send failed"), "{err}");
}

#[test]
fn display_ignores_unparsable_id() {
    let (notifier, _run) = notifier_of(&[("notify-send", "unasigned\n")], &[]);

    notifier
        .display(&display_message("ses_A"))
        .expect("display");
    assert!(
        DesktopNotifier::displayed_for(&notifier, "ses_A").is_empty(),
        "unparsable ID must not be recorded"
    );
}

#[test]
fn display_without_session_is_not_recorded() {
    let (notifier, _run) = notifier_of(&[("notify-send", "1\n")], &[]);

    notifier.display(&display_message("")).expect("display");
    assert_eq!(
        DesktopNotifier::displayed_for(&notifier, "ses_A"),
        Vec::<u32>::new(),
        "sessionless display must not be recorded"
    );
}

#[test]
fn close_session_closes_each_daemon_id() {
    let (notifier, run) = notifier_of(&[], &[]);
    notifier
        .displayed
        .lock()
        .expect("displayed lock")
        .insert("ses_A".into(), vec![17, 18]);

    notifier.close_session("ses_A");

    let calls = run.calls_to("combined_output", "busctl");
    assert_eq!(calls.len(), 2, "{calls:?}");
    for (i, want_id) in ["17", "18"].iter().enumerate() {
        assert_eq!(
            calls[i].args,
            vec_string(&[
                "--user",
                "call",
                "org.freedesktop.Notifications",
                "/org/freedesktop/Notifications",
                "org.freedesktop.Notifications",
                "CloseNotification",
                "u",
                want_id,
            ]),
            "call {i} args"
        );
    }
    assert!(
        DesktopNotifier::displayed_for(&notifier, "ses_A").is_empty(),
        "closed session must be forgotten"
    );
}

#[test]
fn close_unknown_session_does_nothing() {
    let (notifier, run) = notifier_of(&[], &[]);

    notifier.close_session("never_notified");

    assert_eq!(run.total_calls(), 0, "unexpected calls");
}

#[test]
fn sound_player_builds_exact_command() {
    let player_run = Arc::new(RecordingCommander::new([], []));
    let player = new_sound_player(
        player_run.clone() as Arc<dyn Commander>,
        "ffplay -nodisp -autoexit",
        "a.oga",
    );

    player.play().expect("play");
    let calls = player_run.calls_to("start", "ffplay");
    assert_eq!(calls.len(), 1, "{calls:?}");
    assert_eq!(
        calls[0].args,
        vec_string(&["-nodisp", "-autoexit", "a.oga"])
    );
}

#[test]
fn sound_player_without_player_or_file_is_disabled() {
    let rec1 = Arc::new(RecordingCommander::new([], []));
    let p = new_sound_player(rec1.clone() as Arc<dyn Commander>, "", "a.oga");
    assert!(
        p.play().is_ok() && rec1.total_calls() == 0,
        "empty player spec should disable sound, calls = {}",
        rec1.total_calls()
    );

    let rec2 = Arc::new(RecordingCommander::new([], []));
    let p = new_sound_player(rec2.clone() as Arc<dyn Commander>, "paplay", "");
    assert!(
        p.play().is_ok() && rec2.total_calls() == 0,
        "empty sound file should disable sound, calls = {}",
        rec2.total_calls()
    );
}
