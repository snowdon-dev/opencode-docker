use super::*;
use crate::desktop::test_support::RecordingCommander;
use crate::desktop::{new_sound_player, Commander, DesktopNotifier};
use std::sync::Arc;

/// message_line renders a remote message the way a peer would.
fn message_line(m: &Message) -> String {
    // serde_json's compact form matches the Go encoder's.
    format!("{}\n", serde_json::to_string(m).unwrap())
}

/// Harness feeds src through consume_stream with a recording commander, so
/// tests can assert the exact commands built for notify-send, busctl and
/// paplay without executing any of them.
struct Harness {
    run: Arc<RecordingCommander>,
    notifier: Arc<DesktopNotifier>,
    sound: SoundPlayer,
}

impl Harness {
    fn new(stdout: &[(&'static str, &'static str)], fail: &[(&'static str, &'static str)]) -> Self {
        let run = Arc::new(RecordingCommander::new(
            stdout.iter().copied(),
            fail.iter().copied(),
        ));
        let notifier = DesktopNotifier::new(
            run.clone() as Arc<dyn Commander>,
            "notify-send",
            "busctl",
            Box::new(io::sink()),
        );
        let sound = new_sound_player(run.clone() as Arc<dyn Commander>, "paplay", "b.oga");
        Self {
            run,
            notifier: Arc::new(notifier),
            sound,
        }
    }

    fn run(&self, src: &str) -> Result<(String, String)> {
        let mut acks = Vec::new();
        let mut stderr = Vec::new();
        let result = consume_stream(
            io::Cursor::new(src.as_bytes()),
            &mut acks,
            &self.notifier,
            &self.sound,
            &mut stderr,
        );
        result?;
        Ok((
            String::from_utf8(acks).unwrap(),
            String::from_utf8(stderr).unwrap(),
        ))
    }
}

fn notification(id: &str, session: &str) -> Message {
    Message {
        r#type: TYPE_NOTIFICATION.into(),
        id: id.into(),
        session: session.into(),
        title: "t".into(),
        message: "m".into(),
        ..Message::default()
    }
}

#[test]
fn consume_stream_displays_notification_and_acks() {
    let harness = Harness::new(&[("notify-send", "77\n")], &[]);
    let src = message_line(&Message {
        session: "ses_A".into(),
        title: "OpenCode".into(),
        message: "done".into(),
        ..notification("n1", "ses_A")
    });

    let (acks, _stderr) = harness.run(&src).expect("consumeStream");

    // The ACK follows the display, never the other way around: without it
    // a failed display would redeliver forever.
    assert_eq!(acks, "{\"id\":\"n1\"}\n", "ACKs");
    let display = harness.run.calls_to("output", "notify-send");
    assert_eq!(display.len(), 1, "notify-send args = {display:?}");
    assert_eq!(display[0].args.len(), 3);
    assert_eq!(display[0].args[0], "--print-id");
    let sound = harness.run.calls_to("start", "paplay");
    assert_eq!(sound.len(), 1, "paplay args = {sound:?}");
    assert_eq!(sound[0].args, vec!["b.oga"]);
}

#[test]
fn consume_stream_records_daemon_id_for_close() {
    let harness = Harness::new(&[("notify-send", "9\n")], &[]);
    let src = message_line(&notification("n1", "ses_A"));

    let (acks, _stderr) = harness.run(&src).expect("consumeStream");
    assert_eq!(acks, "{\"id\":\"n1\"}\n", "ACKs");
    assert_eq!(
        DesktopNotifier::displayed_for(&harness.notifier, "ses_A"),
        vec![9],
        "displayed ses_A"
    );
}

#[test]
fn consume_stream_closes_session_and_acks() {
    let harness = Harness::new(&[], &[]);
    harness.notifier.seed_displayed("ses_A", vec![7]);
    let src = message_line(&Message {
        r#type: TYPE_CLOSE.into(),
        id: "c1".into(),
        session: "ses_A".into(),
        ..Message::default()
    });

    let (acks, _stderr) = harness.run(&src).expect("consumeStream");

    // A close request is ACKed regardless of how the shutdown went: the
    // notification may already be gone, and an un-ACKed close would be
    // redelivered forever.
    assert_eq!(acks, "{\"id\":\"c1\"}\n", "ACKs");
    let calls = harness.run.calls_to("combined_output", "busctl");
    assert_eq!(calls.len(), 1, "busctl args = {calls:?}");
    assert_eq!(calls[0].args.len(), 8);
    assert_eq!(calls[0].args[6], "u");
    assert_eq!(calls[0].args[7], "7");
}

#[test]
fn consume_stream_accepts_legacy_typeless_message() {
    // A peer or queue file written before Type existed has none; it is a
    // notification.
    let src = "{\"id\":\"old1\",\"session\":\"ses_L\",\"title\":\"t\",\"message\":\"m\",\"created\":\"2026-01-01T00:00:00Z\"}\n";
    let harness = Harness::new(&[("notify-send", "5\n")], &[]);

    let (acks, stderr) = harness.run(src).expect("consumeStream");
    assert_eq!(acks, "{\"id\":\"old1\"}\n", "ACKs");
    assert!(!stderr.contains("failed"), "unexpected failure: {stderr}");
}

#[test]
fn consume_stream_sound_failure_only_warns() {
    let harness = Harness::new(
        &[("notify-send", "5\n")],
        &[("start/paplay", "no pulseaudio")],
    );
    let src = message_line(&notification("n1", "ses_A"));

    let (acks, stderr) = harness
        .run(&src)
        .expect("sound failure must not fail the stream");
    assert_eq!(
        acks, "{\"id\":\"n1\"}\n",
        "notification was displayed so it must be ACKed"
    );
    assert!(
        stderr.contains("sound playback failed"),
        "sound failure was not warned about: {stderr}"
    );
}

#[test]
fn consume_stream_display_failure_stops_without_ack() {
    let harness = Harness::new(&[], &[("/notify-send", "no notification daemon")]);
    let src = message_line(&notification("n1", "ses_A"));

    let err = harness
        .run(&src)
        .expect_err("display failure must stop without an ACK");
    // Both the --print-id attempt and the plain fallback fail: the error
    // must propagate without an ACK, so a reconnecting consumer is offered
    // the message again.
    assert!(
        format!("{err}").contains("notify-send failed"),
        "want display failure, got {err}"
    );
}

#[test]
fn consume_stream_rejects_unknown_type() {
    let src = message_line(&Message {
        r#type: "weird".into(),
        id: "u1".into(),
        ..Message::default()
    });
    let harness = Harness::new(&[], &[]);
    let err = harness.run(&src).expect_err("want unknown type error");
    assert!(format!("{err:#}").contains("unknown type"), "{err}");
}

#[test]
fn consume_stream_rejects_message_without_id() {
    let src = message_line(&Message {
        r#type: TYPE_NOTIFICATION.into(),
        title: "t".into(),
        ..Message::default()
    });
    let harness = Harness::new(&[], &[]);
    let err = harness.run(&src).expect_err("want missing ID error");
    assert!(format!("{err:#}").contains("without an ID"), "{err}");
}

#[test]
fn consume_stream_rejects_invalid_json() {
    let harness = Harness::new(&[], &[]);
    let err = harness
        .run("garbage\n")
        .expect_err("want invalid message error");
    assert!(format!("{err:#}").contains("invalid message"), "{err}");
}
