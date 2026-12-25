//! How the `marge` process stops: run as a service manager runs it, and
//! signalled as one signals it.

use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

/// A running Marge, killed if a test ends without stopping it.
struct Marge {
    child: Child,
    log: mpsc::Receiver<String>,
    port: u16,
}

impl Drop for Marge {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// A config directory of its own for `name`, with one automation.
fn config(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("marge-stop-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("automations.yaml"),
        "- id: a\n  alias: A\n  triggers: [{trigger: event, event_type: nothing}]\n  actions: []\n",
    )
    .unwrap();
    dir
}

fn start(config: &Path) -> Marge {
    start_with(config, &[])
}

fn start_with(config: &Path, settings: &[(&str, &str)]) -> Marge {
    let mut child = Command::new(env!("CARGO_BIN_EXE_marge"))
        .env_clear()
        .env("MARGE_TOKEN", "t")
        .env("MARGE_HTTP_PORT", "0")
        .env("MARGE_LOG_FORMAT", "json")
        .env("MARGE_CONFIG_DIR", config)
        .envs(settings.iter().copied())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let (tx, log) = mpsc::channel();
    let stderr = BufReader::new(child.stderr.take().unwrap());
    std::thread::spawn(move || {
        for line in stderr.lines().map_while(Result::ok) {
            if tx.send(line).is_err() {
                break;
            }
        }
    });
    let mut marge = Marge { child, log, port: 0 };
    let line = marge.wait_for("listening", Duration::from_secs(20));
    let address: serde_json::Value = serde_json::from_str(&line).unwrap();
    let address = address["fields"]["address"].as_str().unwrap();
    marge.port = address.rsplit(':').next().unwrap().parse().unwrap();
    marge
}

impl Marge {
    /// The first log line from now on with `message` as its message.
    fn wait_for(&mut self, message: &str, within: Duration) -> String {
        let until = Instant::now() + within;
        loop {
            let left = until.saturating_duration_since(Instant::now());
            let line = self.log.recv_timeout(left).unwrap_or_else(|_| panic!("no {message:?} within {within:?}"));
            let parsed: serde_json::Value = serde_json::from_str(&line).unwrap();
            if parsed["fields"]["message"] == message {
                return line;
            }
        }
    }

    fn signal(&self, name: &str) {
        let sent = Command::new("kill").args([&format!("-{name}"), &self.child.id().to_string()]).status().unwrap();
        assert!(sent.success());
    }

    /// The exit status, and how long it took from now.
    fn exit(&mut self, within: Duration) -> (ExitStatus, Duration) {
        let started = Instant::now();
        while started.elapsed() < within {
            if let Some(status) = self.child.try_wait().unwrap() {
                return (status, started.elapsed());
            }
            // Waiting on a child with a bound has no blocking form in std.
            std::thread::yield_now();
        }
        panic!("still running after {within:?}");
    }

    /// Ask for a reload whose configuration read never ends: the
    /// automation task is then stuck until the process exits. The
    /// connection is returned so that the request stays open.
    fn stick(&mut self, config: &Path) -> std::net::TcpStream {
        let file = config.join("automations.yaml");
        std::fs::remove_file(&file).unwrap();
        assert!(Command::new("mkfifo").arg(&file).status().unwrap().success());
        let mut http = std::net::TcpStream::connect(("127.0.0.1", self.port)).unwrap();
        write!(
            http,
            "POST /api/services/automation/reload HTTP/1.1\r\nhost: x\r\nauthorization: Bearer t\r\ncontent-length: 0\r\n\r\n"
        )
        .unwrap();
        self.wait_for("reading automations to reload them", Duration::from_secs(5));
        http
    }
}

/// The status line of a POST with a JSON body.
fn post(port: u16, path: &str, body: &str) -> String {
    request(port, "POST", path, body).lines().next().unwrap_or_default().to_string()
}

/// The whole answer, its status and headers included.
fn request(port: u16, method: &str, path: &str, body: &str) -> String {
    use std::io::Read;
    let mut http = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
    write!(
        http,
        "{method} {path} HTTP/1.1\r\nhost: x\r\nauthorization: Bearer t\r\nconnection: close\r\ncontent-type: application/json\r\ncontent-length: {}\r\n\r\n{body}",
        body.len()
    )
    .unwrap();
    let mut answer = String::new();
    http.read_to_string(&mut answer).unwrap();
    answer
}

fn saved(config: &Path) -> bool {
    config.join(".storage/restore_state").exists()
}

#[test]
fn a_stop_saves_and_exits_0() {
    let dir = config("clean");
    let mut marge = start(&dir);
    let _ = std::fs::remove_file(dir.join(".storage/restore_state"));
    marge.signal("TERM");
    let (status, _) = marge.exit(Duration::from_secs(5));
    assert_eq!(status.code(), Some(0));
    assert!(saved(&dir));
}

#[test]
fn sighup_stops_as_sigterm_does() {
    let dir = config("hup");
    let mut marge = start(&dir);
    marge.signal("HUP");
    let (status, _) = marge.exit(Duration::from_secs(5));
    assert_eq!(status.code(), Some(0));
}

#[test]
fn a_stuck_stop_saves_and_exits_1_after_its_deadline() {
    let dir = config("deadline");
    let mut marge = start(&dir);
    let _open = marge.stick(&dir);
    let _ = std::fs::remove_file(dir.join(".storage/restore_state"));
    marge.signal("TERM");
    marge.wait_for("stopping", Duration::from_secs(5));
    let (status, took) = marge.exit(Duration::from_secs(14));
    assert_eq!(status.code(), Some(1));
    assert!(took >= Duration::from_secs(9), "{took:?}");
    assert!(saved(&dir));
}

#[test]
fn a_second_signal_ends_a_stuck_stop_with_a_save() {
    let dir = config("twice");
    let mut marge = start(&dir);
    let _open = marge.stick(&dir);
    let _ = std::fs::remove_file(dir.join(".storage/restore_state"));
    marge.signal("TERM");
    marge.wait_for("stopping", Duration::from_secs(5));
    marge.signal("INT");
    let (status, took) = marge.exit(Duration::from_secs(5));
    assert_eq!(status.code(), Some(1));
    assert!(took < Duration::from_secs(4), "{took:?}");
    assert!(saved(&dir));
}

#[test]
fn a_storage_another_marge_holds_exits_1_to_be_retried() {
    let dir = config("busy");
    let _first = start(&dir);
    let second = Command::new(env!("CARGO_BIN_EXE_marge"))
        .env_clear()
        .env("MARGE_TOKEN", "t")
        .env("MARGE_HTTP_PORT", "0")
        .env("MARGE_CONFIG_DIR", &dir)
        .stderr(Stdio::null())
        .status()
        .unwrap();
    assert_eq!(second.code(), Some(1));
}

/// The oracle starts in recovery mode, with no integrations, when its
/// automations.yaml cannot be used; Marge refuses to start. A fresh
/// install has none, which is no automations, as is an empty file.
#[test]
fn an_unusable_automations_file_stops_marge_and_a_missing_or_empty_one_does_not() {
    let dir = config("unusable");
    std::fs::write(dir.join("automations.yaml"), "a: [").unwrap();
    let child = Command::new(env!("CARGO_BIN_EXE_marge"))
        .env_clear()
        .env("MARGE_TOKEN", "t")
        .env("MARGE_HTTP_PORT", "0")
        .env("MARGE_CONFIG_DIR", &dir)
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut refused = Marge { child, log: mpsc::channel().1, port: 0 };
    assert_eq!(refused.exit(Duration::from_secs(5)).0.code(), Some(2));
    // One too large is refused before it is read.
    let dir = config("too-large");
    std::fs::write(dir.join("automations.yaml"), format!("[]{}", " ".repeat(4 << 20))).unwrap();
    let big = Command::new(env!("CARGO_BIN_EXE_marge")).env("MARGE_CONFIG_DIR", &dir).env("MARGE_TOKEN", "t").output().unwrap();
    assert_eq!(big.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&big.stderr).contains("larger than 4 MiB"));
    for (name, file) in [("missing", None), ("empty", Some(""))] {
        let dir = config(name);
        match file {
            None => std::fs::remove_file(dir.join("automations.yaml")).unwrap(),
            Some(text) => std::fs::write(dir.join("automations.yaml"), text).unwrap(),
        }
        let mut marge = start(&dir);
        marge.signal("TERM");
        assert_eq!(marge.exit(Duration::from_secs(5)).0.code(), Some(0), "{name}");
    }
}

#[test]
fn an_empty_config_dir_is_unset_and_keeps_nothing() {
    let cwd = config("empty-dir");
    let mut child = Command::new(env!("CARGO_BIN_EXE_marge"))
        .env_clear()
        .env("MARGE_TOKEN", "t")
        .env("MARGE_HTTP_PORT", "0")
        .env("MARGE_LOG_FORMAT", "json")
        .env("MARGE_CONFIG_DIR", "")
        .current_dir(&cwd)
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let (tx, log) = mpsc::channel();
    let stderr = BufReader::new(child.stderr.take().unwrap());
    std::thread::spawn(move || {
        for line in stderr.lines().map_while(Result::ok) {
            let _ = tx.send(line);
        }
    });
    let mut marge = Marge { child, log, port: 0 };
    marge.wait_for("neither MARGE_STORAGE_DIR nor MARGE_CONFIG_DIR is set; nothing is kept between runs", Duration::from_secs(20));
    marge.wait_for("listening", Duration::from_secs(20));
    marge.signal("TERM");
    assert_eq!(marge.exit(Duration::from_secs(5)).0.code(), Some(0));
    assert!(!cwd.join(".storage").exists());
}

/// The review at e343bea: two automations on `automation_triggered` double
/// the backlog until Marge gives up. It now saves before it exits.
#[test]
fn falling_too_far_behind_saves_and_exits_1() {
    let dir = config("backlog");
    std::fs::write(
        dir.join("automations.yaml"),
        "- {id: a, alias: A, mode: parallel, max: 100000, triggers: [{trigger: event, event_type: automation_triggered}, {trigger: event, event_type: go}], actions: []}\n\
         - {id: b, alias: B, mode: parallel, max: 100000, triggers: [{trigger: event, event_type: automation_triggered}], actions: []}\n",
    )
    .unwrap();
    let mut marge = start(&dir);
    let _ = std::fs::remove_file(dir.join(".storage/restore_state"));
    let mut http = std::net::TcpStream::connect(("127.0.0.1", marge.port)).unwrap();
    write!(http, "POST /api/events/go HTTP/1.1\r\nhost: x\r\nauthorization: Bearer t\r\ncontent-length: 0\r\n\r\n").unwrap();
    marge.wait_for("automations are too far behind; saving and exiting", Duration::from_secs(30));
    let (status, _) = marge.exit(Duration::from_secs(5));
    assert_eq!(status.code(), Some(1));
    assert!(saved(&dir));
}

/// The harness moves the clock forward only where it was asked for.
#[test]
fn the_test_clock_moves_only_when_it_is_on() {
    let advance = |marge: &Marge, body| post(marge.port, "/api/oracle_clock/advance", body);
    let off = start(&config("clock-off"));
    assert_eq!(advance(&off, r#"{"seconds": 5}"#), "HTTP/1.1 404 Not Found");
    let on = start_with(&config("clock-on"), &[("MARGE_TEST_CLOCK", "advanceable")]);
    assert_eq!(advance(&on, r#"{"seconds": 5}"#), "HTTP/1.1 200 OK");
    assert_eq!(advance(&on, r#"{"seconds": 0}"#), "HTTP/1.1 400 Bad Request");
    assert_eq!(advance(&on, r#"{"seconds": -1}"#), "HTTP/1.1 400 Bad Request");
    for refused in ["advanceable+", "advanceable+-5", "advanceable+NaN", "advanceable+1e300", "on"] {
        let out = Command::new(env!("CARGO_BIN_EXE_marge")).env("MARGE_TOKEN", "t").env("MARGE_TEST_CLOCK", refused).output().unwrap();
        assert_eq!(out.status.code(), Some(2), "{refused}");
    }
}

/// A delay ends in real time when nothing moves the clock: the automation
/// task sleeps until then, and wakes.
#[test]
fn a_delay_wakes_the_automation_task_when_it_ends() {
    let dir = config("delay");
    std::fs::write(
        dir.join("automations.yaml"),
        "- id: d\n  alias: D\n  triggers: [{trigger: event, event_type: go}]\n  actions: [{delay: 0.2}]\n",
    )
    .unwrap();
    let mut marge = start_with(&dir, &[("MARGE_LOG", "marge=debug")]);
    assert_eq!(post(marge.port, "/api/events/go", ""), "HTTP/1.1 200 OK");
    marge.wait_for("woken by the clock: a delay may have ended", Duration::from_secs(5));
}

/// Moving the test clock past a timer wakes the automation task by itself,
/// with no event or message to follow.
#[test]
fn moving_the_test_clock_rings_the_timers_it_passes() {
    let dir = config("clock-wakes");
    std::fs::write(
        dir.join("automations.yaml"),
        "- id: d\n  alias: D\n  triggers: [{trigger: event, event_type: go}]\n  actions: [{delay: 3600}]\n",
    )
    .unwrap();
    let mut marge = start_with(&dir, &[("MARGE_TEST_CLOCK", "advanceable"), ("MARGE_LOG", "marge=debug")]);
    assert_eq!(post(marge.port, "/api/events/go", ""), "HTTP/1.1 200 OK");
    // The task takes the event before it answers the second call.
    for _ in 0..2 {
        assert_eq!(post(marge.port, "/api/services/automation/turn_on", r#"{"entity_id": "all"}"#), "HTTP/1.1 200 OK");
    }
    assert_eq!(post(marge.port, "/api/oracle_clock/advance", r#"{"seconds": 3601}"#), "HTTP/1.1 200 OK");
    marge.wait_for("woken by the clock: a delay may have ended", Duration::from_secs(5));
}

/// The time zone is taken from the environment, and one Marge does not
/// know stops it rather than leave automations hours out.
#[test]
fn the_time_zone_is_the_one_given_or_marge_does_not_start() {
    let dir = config("time-zone");
    let marge = start_with(&dir, &[("MARGE_TIME_ZONE", "Europe/Berlin")]);
    assert!(request(marge.port, "GET", "/api/config", "").contains(r#""time_zone":"Europe/Berlin""#));
    let bad = Command::new(env!("CARGO_BIN_EXE_marge"))
        .env("MARGE_CONFIG_DIR", config("bad-time-zone"))
        .env("MARGE_TIME_ZONE", "Europe/Atlantis")
        .output()
        .unwrap();
    assert_eq!(bad.status.code(), Some(2));
}
