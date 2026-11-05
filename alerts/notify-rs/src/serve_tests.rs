use super::*;
use crate::queue::write_queue_file;
use std::sync::{Arc, Condvar, Mutex as SysMutex};
use std::time::{Duration, Instant};

/// blocking_reader returns EOF only after its flag is set, so a test
/// controls when serve_stream stops reading ACKs.
#[derive(Clone)]
struct BlockingReader(Arc<(SysMutex<bool>, Condvar)>);

impl BlockingReader {
    fn new() -> Self {
        Self(Arc::new((SysMutex::new(false), Condvar::new())))
    }
    fn release(&self) {
        let (m, cv) = &*self.0;
        *m.lock().unwrap() = true;
        cv.notify_all();
    }
}

impl Read for BlockingReader {
    fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
        let (m, cv) = &*self.0;
        let mut released = m.lock().unwrap();
        while !*released {
            released = cv.wait(released).unwrap();
        }
        Ok(0) // EOF
    }
}

/// out_shared lets a test poll what the worker thread has written.
#[derive(Clone, Default)]
struct SharedOut(Arc<SysMutex<Vec<u8>>>);

impl Write for SharedOut {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// serve_test_dir returns a fresh queue directory together with the guard
/// that owns it. The caller must keep the guard bound for the whole test:
/// it deletes the directory on drop, so nothing is left behind in /tmp —
/// never `mem::forget` it, that is exactly what used to leak.
fn serve_test_dir() -> (tempfile::TempDir, std::path::PathBuf) {
    let root = tempfile::TempDir::new().expect("tempdir");
    let dir = root.path().join("queue");
    std::fs::create_dir_all(&dir).expect("create queue");
    (root, dir)
}

fn msg(type_: &str, id: &str, session: &str) -> Message {
    Message {
        r#type: type_.into(),
        id: id.into(),
        session: session.into(),
        created: chrono::Utc::now(),
        ..Message::default()
    }
}

/// run feeds the reader through serve_stream on the current thread.
fn run(
    dir: &Path,
    input: impl Read + Send + 'static,
    wake: &Receiver<()>,
    watch_err: &Receiver<anyhow::Error>,
) -> (Vec<u8>, Result<()>) {
    let mut out = Vec::new();
    let mut stderr = Vec::new();
    let r = serve_stream(dir, Box::new(input), &mut out, wake, watch_err, &mut stderr);
    (out, r)
}

fn read_output(out: &[u8]) -> Vec<Message> {
    String::from_utf8_lossy(out)
        .lines()
        .filter(|l| !l.is_empty())
        .map(|l| serde_json::from_str::<Message>(l).expect("parse serve output line"))
        .collect()
}

#[test]
fn serve_stream_delivers_pending_in_order() {
    let (_root, dir) = serve_test_dir();
    write_queue_file(&dir, &msg(TYPE_NOTIFICATION, "b2", "ses_A")).unwrap();
    write_queue_file(&dir, &msg(TYPE_CLOSE, "a1", "ses_B")).unwrap();

    let (out, res) = run(
        &dir,
        io::Cursor::new(""),
        &crossbeam_channel::bounded(1).1,
        &crossbeam_channel::bounded::<anyhow::Error>(1).1,
    );
    res.expect("serveStream");

    let messages = read_output(&out);
    assert_eq!(messages.len(), 2, "{messages:?}");
    // Files whose names sort first are delivered first, regardless of
    // type: the ACK machinery treats them uniformly. Nothing is removed
    // without an ACK.
    assert_eq!(messages[0].id, "a1");
    assert_eq!(messages[1].id, "b2");
    for id in ["a1", "b2"] {
        assert!(
            dir.join(format!("{id}.json")).exists(),
            "un-ACKed {id} must survive"
        );
    }
}

#[test]
fn serve_stream_accepts_legacy_typeless_queue_file() {
    // Queue files written before Type existed are delivered as
    // notifications.
    let (_root, dir) = serve_test_dir();
    std::fs::write(
        dir.join("legacy.json"),
        r#"{"id":"old1","session":"ses_L","title":"t","message":"m","created":"2026-01-01T00:00:00Z"}"#,
    )
    .unwrap();

    let (out, res) = run(
        &dir,
        io::Cursor::new(""),
        &crossbeam_channel::bounded(1).1,
        &crossbeam_channel::bounded::<anyhow::Error>(1).1,
    );
    res.unwrap();
    let messages = read_output(&out);
    assert_eq!(messages.len(), 1);
    assert_eq!(messages[0].r#type, TYPE_NOTIFICATION);
}

#[test]
fn serve_stream_skips_invalid_and_unknown_types() {
    let (_root, dir) = serve_test_dir();
    std::fs::write(dir.join("bad.json"), b"not json").unwrap();
    let unknown = msg("weird", "u1", "");
    std::fs::write(
        dir.join("unknown.json"),
        serde_json::to_string(&unknown).unwrap(),
    )
    .unwrap();
    write_queue_file(&dir, &msg(TYPE_NOTIFICATION, "ok1", "")).unwrap();

    let mut err_buf = Vec::new();
    let mut out = Vec::new();
    serve_stream(
        &dir,
        Box::new(io::Cursor::new("")),
        &mut out,
        &crossbeam_channel::bounded(1).1,
        &crossbeam_channel::bounded::<anyhow::Error>(1).1,
        &mut err_buf,
    )
    .expect("serveStream");

    let messages = read_output(&out);
    assert_eq!(messages.len(), 1, "want only the valid notification");
    assert_eq!(messages[0].id, "ok1");
    let stderr_txt = String::from_utf8_lossy(&err_buf);
    assert!(
        stderr_txt.contains("Skipping invalid queue file"),
        "malformed file was not reported: {stderr_txt}"
    );
    assert!(
        stderr_txt.contains("unknown type"),
        "unknown type was not reported: {stderr_txt}"
    );
    // Skipped files are never destroyed, only reported.
    for name in ["bad.json", "unknown.json"] {
        assert!(dir.join(name).exists(), "{name} should have survived");
    }
}

#[test]
fn serve_stream_acks_remove_files() {
    let (_root, dir) = serve_test_dir();
    for id in ["x1", "x2"] {
        write_queue_file(&dir, &msg(TYPE_NOTIFICATION, id, "")).unwrap();
    }

    // The ACK reader reaches EOF immediately after both ACKs: this
    // exercises the disconnect drain, processing must still happen before
    // serve returns.
    let acks = "{\"id\":\"x1\"}\n{\"id\":\"x2\"}\n";
    let (out, res) = run(
        &dir,
        io::Cursor::new(acks),
        &crossbeam_channel::bounded(1).1,
        &crossbeam_channel::bounded::<anyhow::Error>(1).1,
    );
    res.expect("serveStream");
    assert_eq!(read_output(&out).len(), 2);
    assert_eq!(
        std::fs::read_dir(&dir).unwrap().count(),
        0,
        "ACKed files were not removed"
    );
}

#[test]
fn serve_stream_rescans_on_wake() {
    let (_root, dir) = serve_test_dir();
    write_queue_file(&dir, &msg(TYPE_NOTIFICATION, "f0", "")).unwrap();

    let (wake_tx, wake_rx) = crossbeam_channel::bounded::<()>(1);
    let (watch_err_tx, watch_err_rx) = crossbeam_channel::bounded::<anyhow::Error>(1);
    let (done_tx, done_rx) = crossbeam_channel::bounded::<Result<()>>(1);
    let out = SharedOut::default();
    let mut stderr = SharedOut::default();
    let reader = BlockingReader::new();

    {
        let dir = dir.clone();
        let mut out = out.clone();
        let reader = reader.clone();
        std::thread::spawn(move || {
            let result = serve_stream(
                &dir,
                Box::new(reader),
                &mut out,
                &wake_rx,
                &watch_err_rx,
                &mut stderr,
            );
            let _ = done_tx.send(result);
            let _ = watch_err_tx; // the sender must outlive the select call
        });
    }

    // waitFor: initial delivery of f0.
    let deadline = Instant::now() + Duration::from_secs(5);
    while !String::from_utf8_lossy(&out.0.lock().unwrap()).contains("\"f0\"") {
        assert!(
            Instant::now() < deadline,
            "initial delivery of f0 did not happen in time"
        );
        std::thread::sleep(Duration::from_millis(10));
    }

    write_queue_file(&dir, &msg(TYPE_NOTIFICATION, "f1", "")).unwrap();
    wake_tx.send(()).expect("wake");

    // waitFor: rescanned delivery of f1.
    let deadline = Instant::now() + Duration::from_secs(5);
    while !String::from_utf8_lossy(&out.0.lock().unwrap()).contains("\"f1\"") {
        assert!(
            Instant::now() < deadline,
            "rescanned delivery of f1 did not happen in time"
        );
        std::thread::sleep(Duration::from_millis(10));
    }

    reader.release();
    done_rx
        .recv_timeout(Duration::from_secs(5))
        .unwrap()
        .expect("serveStream");
}

#[test]
fn serve_stream_rejects_invalid_ack() {
    let (_root, dir) = serve_test_dir();
    let mut out = Vec::new();
    let err = serve_stream(
        &dir,
        Box::new(io::Cursor::new("not an ack\n")),
        &mut out,
        &crossbeam_channel::bounded(1).1,
        &crossbeam_channel::bounded::<anyhow::Error>(1).1,
        &mut Vec::new(),
    )
    .expect_err("want invalid ACK error");
    assert!(format!("{err:#}").contains("invalid ACK"), "{err}");
}

#[test]
fn serve_stream_ignores_empty_ack() {
    let (_root, dir) = serve_test_dir();
    write_queue_file(&dir, &msg(TYPE_NOTIFICATION, "k1", "")).unwrap();

    // An ACK without an ID identifies nothing and must not remove a file.
    let mut out = Vec::new();
    serve_stream(
        &dir,
        Box::new(io::Cursor::new("{\"id\":\"\"}\n")),
        &mut out,
        &crossbeam_channel::bounded(1).1,
        &crossbeam_channel::bounded::<anyhow::Error>(1).1,
        &mut Vec::new(),
    )
    .expect("serveStream");
    assert!(
        dir.join("k1.json").exists(),
        "k1.json should have survived an empty ACK"
    );
}

#[test]
fn handle_ack_ignores_id_that_was_not_sent() {
    let (_root, dir) = serve_test_dir();
    let path = dir.join("k1.json");
    std::fs::write(&path, b"queued").unwrap();

    handle_ack(&dir, &mut HashSet::new(), Ack { id: "k1".into() }).unwrap();

    assert!(path.exists(), "an unsolicited ACK must not remove a file");
}

#[test]
fn handle_ack_rejects_path_like_sent_id() {
    let (_root, dir) = serve_test_dir();
    let path = dir.join("k1.json");
    std::fs::write(&path, b"queued").unwrap();
    let mut sent = HashSet::from(["../k1".to_string()]);

    handle_ack(&dir, &mut sent, Ack { id: "../k1".into() }).unwrap();

    assert!(path.exists(), "a path-like ID must not remove a queue file");
}

#[test]
fn lock_queue_allows_one_holder() {
    let (_root, dir) = serve_test_dir();
    let first = lock_queue(&dir).expect("first lockQueue");
    assert!(
        lock_queue(&dir).is_err(),
        "second lockQueue must fail: only one consume listener is supported"
    );
    drop(first);
    assert!(lock_queue(&dir).is_ok(), "lockQueue after release");
}
