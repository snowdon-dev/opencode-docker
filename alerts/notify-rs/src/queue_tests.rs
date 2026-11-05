use super::*;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::sync::{Mutex, MutexGuard, OnceLock};

// The queue helpers read OPENCODE_NOTIFY_QUEUE from the process
// environment; a static mutex keeps the parallel test threads from
// clobbering each other's value.
static ENV_LOCK: OnceLock<Mutex<()>> = OnceLock::new();

fn lock_env() -> MutexGuard<'static, ()> {
    ENV_LOCK
        .get_or_init(|| Mutex::new(()))
        .lock()
        .expect("env lock")
}

/// QueueEnv points OPENCODE_NOTIFY_QUEUE at a fresh temporary directory for
/// one test and cleans up when it drops.
///
/// The directory must outlive the test body (the helpers here write queue
/// files directly into it), so the TempDir is owned by this guard rather
/// than dropped at the end of the setup helper — and never forgotten:
/// `Drop` restores the previous environment value and deletes the
/// directory, even when the test panics. Tests bind it after `lock_env()`,
/// so in reverse declaration order cleanup runs while the env mutex is
/// still held and no other test ever observes the stale value.
struct QueueEnv {
    root: tempfile::TempDir,
    previous: Option<std::ffi::OsString>,
}

impl QueueEnv {
    fn new() -> Self {
        let root = tempfile::TempDir::new().expect("tempdir");
        let dir = root.path().join("queue");
        let previous = std::env::var_os("OPENCODE_NOTIFY_QUEUE");
        std::env::set_var("OPENCODE_NOTIFY_QUEUE", &dir);
        fs::create_dir_all(&dir).expect("create queue");
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).expect("chmod queue");
        Self { root, previous }
    }

    fn dir(&self) -> std::path::PathBuf {
        self.root.path().join("queue")
    }
}

impl Drop for QueueEnv {
    fn drop(&mut self) {
        // Fields drop after this method, so the environment is restored
        // while the directory it pointed at still exists.
        match &self.previous {
            Some(v) => std::env::set_var("OPENCODE_NOTIFY_QUEUE", v),
            None => std::env::remove_var("OPENCODE_NOTIFY_QUEUE"),
        }
    }
}

/// test_queue_dir hands the test its queue directory plus the guard that
/// owns it; the caller must keep the guard alive until the test finishes.
fn test_queue_dir(env: &MutexGuard<'static, ()>) -> (QueueEnv, std::path::PathBuf) {
    let _ = env;
    let q = QueueEnv::new();
    let dir = q.dir();
    (q, dir)
}

fn now() -> DateTime<Utc> {
    Utc::now()
}

fn write_file(dir: &Path, name: &str, data: &[u8]) -> std::path::PathBuf {
    let path = dir.join(name);
    fs::write(&path, data).expect("write file");
    path
}

fn read_message(path: &Path) -> Message {
    serde_json::from_slice(&fs::read(path).expect("read message")).expect("parse message")
}

fn msg(type_: &str, id: &str, session: &str) -> Message {
    Message {
        r#type: type_.into(),
        id: id.into(),
        session: session.into(),
        created: now(),
        ..Message::default()
    }
}

fn write(dir: &Path, m: &Message) {
    write_queue_file(dir, m).expect("write queue file");
}

#[test]
fn enqueue_writes_notification() {
    let _env = lock_env();
    let (_root, dir) = test_queue_dir(&_env);

    let args = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
    enqueue(&args(&[
        "-session",
        "ses_A",
        "-session-title",
        "Fix the login flow",
        "OpenCode",
        "A body",
    ]))
    .expect("enqueue");

    let messages = list(&dir);
    assert_eq!(messages.len(), 1);
    let m = &messages[0];
    assert_eq!(m.r#type, TYPE_NOTIFICATION);
    assert!(!m.id.is_empty());
    assert_eq!(m.session, "ses_A");
    assert_eq!(m.session_title, "Fix the login flow");
    assert_eq!(m.title, "OpenCode");
    assert_eq!(m.message, "A body");
    assert!(
        m.created != chrono::DateTime::<Utc>::default(),
        "Created is zero"
    );

    // Permissions must be private, like the Go 0700/0600 modes.
    let mode = fs::metadata(&dir)
        .expect("stat queue dir")
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(mode, 0o700);
    let file_mode = fs::metadata(dir.join(format!("{}.json", m.id)))
        .expect("file exists")
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(file_mode, 0o600);
}

fn list(dir: &Path) -> Vec<Message> {
    let mut out = vec![];
    for e in fs::read_dir(dir).expect("list queue") {
        let e = e.expect("entry");
        if e.file_type().unwrap().is_dir() || !e.file_name().to_string_lossy().ends_with(".json") {
            continue;
        }
        out.push(read_message(&e.path()));
    }
    out
}

#[test]
fn enqueue_without_session_omits_it() {
    let _env = lock_env();
    let (_root, dir) = test_queue_dir(&_env);

    enqueue(&["OpenCode".into(), "plain".into()]).expect("enqueue");

    let m = &list(&dir)[0];
    assert!(m.session.is_empty());
    // The session keys are omitempty: a sessionless notification must not
    // claim either, so a close request can never match it by accident and
    // no display-only title leaks in.
    let raw = fs::read_to_string(dir.join(format!("{}.json", m.id))).expect("read raw");
    assert!(!raw.contains("\"session\""), "session key present: {raw}");
    assert!(
        !raw.contains("\"sessionTitle\""),
        "sessionTitle key present: {raw}"
    );
}

#[test]
fn enqueue_requires_title_and_message() {
    let _env = lock_env();
    let (_root, _) = test_queue_dir(&_env);
    assert!(enqueue(&["only one".into()]).is_err());
    assert!(enqueue(&[]).is_err());
}

#[test]
fn close_removes_queued_notifications_and_queues_close_request() {
    let _env = lock_env();
    let (_root, dir) = test_queue_dir(&_env);
    for args in [
        ["-session", "ses_A", "t1", "m1"],
        ["-session", "ses_A", "t2", "m2"],
        ["-session", "ses_B", "t3", "m3"],
        ["-session", "ses_A", "t4", "m4"],
    ] {
        enqueue(&args.iter().map(|s| s.to_string()).collect::<Vec<_>>()).expect("enqueue");
    }

    close_notifications(&["-session".to_string(), "ses_A".to_string()]).expect("close");

    let mut notifications = 0;
    let mut closes = 0;
    for m in list(&dir) {
        if m.r#type == TYPE_NOTIFICATION {
            notifications += 1;
            assert_ne!(
                m.session, "ses_A",
                "queued notification for ses_A survived close: {}",
                m.title
            );
        } else if m.r#type == TYPE_CLOSE {
            closes += 1;
            assert_eq!(m.session, "ses_A", "close request Session");
        } else {
            panic!("unexpected message type {:?}", m.r#type);
        }
    }
    assert_eq!(notifications, 1, "only ses_B's notification remains");
    assert_eq!(closes, 1, "one close request");
}

#[test]
fn close_requires_session() {
    let _env = lock_env();
    let (_root, _) = test_queue_dir(&_env);
    assert!(close_notifications(&[]).is_err());
}

#[test]
fn remove_queued_notifications_keeps_other_files() {
    let _env = lock_env();
    let (_root, dir) = test_queue_dir(&_env);

    // A malformed file and a close request for the same session must both
    // survive: removeQueuedNotifications only deletes displayable
    // notifications of that session.
    write_file(&dir, "bad.json", b"not json");
    write(&dir, &msg(TYPE_CLOSE, "close1", "ses_A"));

    remove_queued_notifications(&dir, "ses_A").expect("remove");

    for name in ["bad.json", "close1.json"] {
        assert!(dir.join(name).exists(), "{name} should have survived");
    }
}

// Silence the unused PermissionsExt import when a helper changes.
#[allow(dead_code)]
fn _perm_helper(p: &Path) -> u32 {
    fs::metadata(p).map_or(0, |m| m.permissions().mode())
}
