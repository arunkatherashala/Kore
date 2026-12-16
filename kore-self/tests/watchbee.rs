//! watchbee exit tests (docs/WATCHBEE.md): temp homes, ephemeral ports, test-only fake child.
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

const EXE: &str = env!("CARGO_BIN_EXE_kore-self");
const OWNER: &str = "tester";

/// An ephemeral port no other test in this binary was given.
fn free_port() -> u16 {
    static GIVEN: std::sync::Mutex<Vec<u16>> = std::sync::Mutex::new(Vec::new());
    loop {
        let p = TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
        let mut g = GIVEN.lock().unwrap();
        if !g.contains(&p) {
            g.push(p);
            return p;
        }
    }
}

struct Bee {
    home: PathBuf,
    port: u16,
    child: Option<Child>,
}

fn setup(home: &Path, cmd: &str) {
    std::fs::create_dir_all(home.join(OWNER)).unwrap();
    std::fs::write(home.join("cmd.txt"), cmd).unwrap();
}

fn spawn(home: &Path, port: u16) -> Child {
    Command::new(EXE)
        .args(["--watchbee", "--port", &port.to_string(), "--owner", OWNER])
        .env("KORE_SELF_HOME", home)
        .env("KORE_WATCHBEE_TEST", "1")
        .env("KORE_WATCHBEE_UNIT_MS", "10")
        .env("KORE_WATCHBEE_FAKE_CMD", home.join("cmd.txt"))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap()
}

impl Bee {
    fn start(home: &Path, port: u16) -> Bee {
        Bee { home: home.to_path_buf(), port, child: Some(spawn(home, port)) }
    }
    /// Kill switch; returns watchbee's exit code.
    fn stop(&mut self) -> i32 {
        std::fs::write(self.home.join(OWNER).join("controller.txt"), "watchbee = off\n").unwrap();
        let mut c = self.child.take().unwrap();
        let t = Instant::now();
        loop {
            if let Some(st) = c.try_wait().unwrap() {
                return st.code().unwrap_or(-1);
            }
            if t.elapsed() > Duration::from_secs(20) {
                let _ = c.kill();
                let _ = c.wait();
                panic!("watchbee did not stop");
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

impl Drop for Bee {
    fn drop(&mut self) {
        if self.child.is_some() {
            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| self.stop()));
        }
    }
}

/// (event, delay_ms) rows of watchbee_log.kore, read through `kore-self --kore-dump`.
fn events(home: &Path) -> Vec<(String, i64)> {
    let f = home.join("watchbee_log.kore");
    if !f.exists() {
        return vec![];
    }
    for _ in 0..20 {
        let out = Command::new(EXE).arg("--kore-dump").arg(&f).env("KORE_SELF_HOME", home).output().unwrap();
        let text = String::from_utf8_lossy(&out.stdout).to_string();
        let mut lines = text.lines();
        let Some(head) = lines.next() else {
            std::thread::sleep(Duration::from_millis(20));
            continue;
        };
        let cols: Vec<&str> = head.split('\t').collect();
        let (Some(ei), Some(di)) = (
            cols.iter().position(|c| c.starts_with("event:")),
            cols.iter().position(|c| c.starts_with("delay_ms:")),
        ) else {
            std::thread::sleep(Duration::from_millis(20));
            continue;
        };
        return lines
            .map(|l| l.split('\t').collect::<Vec<_>>())
            .filter(|c| c.len() > ei.max(di))
            .map(|c| (c[ei].to_string(), c[di].parse().unwrap_or(-1)))
            .collect();
    }
    panic!("cannot dump watchbee_log.kore");
}

fn count(home: &Path, ev: &str) -> usize {
    events(home).iter().filter(|(e, _)| e == ev).count()
}

fn wait_for(what: &str, secs: u64, mut f: impl FnMut() -> bool) {
    let t = Instant::now();
    while !f() {
        assert!(t.elapsed() < Duration::from_secs(secs), "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn served(port: u16) -> bool {
    TcpStream::connect_timeout(&([127, 0, 0, 1], port).into(), Duration::from_millis(200)).is_ok()
}

#[test]
fn wb_i_crash_restarts_with_backoff() {
    let d = tempfile::tempdir().unwrap();
    setup(d.path(), "crash");
    let mut bee = Bee::start(d.path(), free_port());
    wait_for("5 backoffs", 30, || count(d.path(), "backoff") >= 5);
    assert_eq!(bee.stop(), 0);
    let delays: Vec<i64> = events(d.path()).into_iter().filter(|(e, _)| e == "backoff").map(|(_, d)| d).take(5).collect();
    assert_eq!(delays, vec![50, 100, 300, 600, 600]);
    let ev = events(d.path());
    let n = |k: &str| ev.iter().filter(|(e, _)| e == k).count();
    assert!(n("exit") >= 5 && n("restart") >= 4, "{ev:?}");
}

#[test]
fn wb_ii_single_instance_and_stale_takeover() {
    let d = tempfile::tempdir().unwrap();
    setup(d.path(), "ok");
    // a PID that is dead: a process that already exited
    let mut dead = Command::new(EXE).arg("--watchbee-fake-child").stderr(Stdio::null()).spawn().unwrap();
    let dead_pid = dead.id();
    dead.wait().unwrap();
    std::fs::write(d.path().join("watchbee.pid"), dead_pid.to_string()).unwrap();
    let port = free_port();
    let mut a = Bee::start(d.path(), port);
    wait_for("start", 20, || count(d.path(), "start") >= 1);
    assert_eq!(count(d.path(), "stale_takeover"), 1);
    let mut b = spawn(d.path(), port);
    let t = Instant::now();
    let code = loop {
        if let Some(st) = b.try_wait().unwrap() {
            break st.code().unwrap_or(-1);
        }
        if t.elapsed() > Duration::from_secs(20) {
            let _ = b.kill();
            panic!("second watchbee did not refuse");
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    assert_eq!(code, 4);
    assert!(count(d.path(), "lock_held") >= 1);
    assert_eq!(count(d.path(), "start"), 1, "the second watchbee started no daemon");
    assert_eq!(a.stop(), 0);
}

#[test]
fn wb_iii_port_in_use_no_second_daemon() {
    let d = tempfile::tempdir().unwrap();
    setup(d.path(), "ok");
    let port = free_port();
    let other = TcpListener::bind(("127.0.0.1", port)).unwrap();
    let mut bee = Bee::start(d.path(), port);
    wait_for("port_wait", 20, || count(d.path(), "port_wait") >= 1);
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(count(d.path(), "start"), 0);
    assert_eq!(bee.stop(), 0);
    drop(other);
}

#[test]
fn wb_iv_brain_lock_hash_mismatch_refused() {
    let d = tempfile::tempdir().unwrap();
    setup(d.path(), "ok");
    std::fs::write(
        d.path().join(OWNER).join("brain.lock"),
        format!("binary = {EXE}\nsha256 = {}\n", "0".repeat(64)),
    )
    .unwrap();
    let port = free_port();
    let mut bee = Bee::start(d.path(), port);
    wait_for("hash_refusal", 20, || count(d.path(), "hash_refusal") >= 1);
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(count(d.path(), "start"), 0);
    assert!(!served(port));
    assert_eq!(bee.stop(), 0);
}

#[test]
fn wb_v_kill_switch_stops_child_and_exits() {
    let d = tempfile::tempdir().unwrap();
    setup(d.path(), "ok");
    let port = free_port();
    let mut bee = Bee::start(d.path(), port);
    wait_for("child serving", 20, || served(port));
    assert_eq!(bee.stop(), 0);
    assert_eq!(count(d.path(), "stop"), 1);
    wait_for("port released", 10, || !served(port));
    // the human line exists too
    assert!(std::fs::read_to_string(d.path().join("watchbee.log")).unwrap().contains(" stop "));
}

#[test]
fn wb_vi_health_failure_restarts() {
    let d = tempfile::tempdir().unwrap();
    setup(d.path(), "hang");
    let mut bee = Bee::start(d.path(), free_port());
    wait_for("health_fail + restart", 30, || {
        let ev = events(d.path());
        ev.iter().any(|(e, _)| e == "health_fail") && ev.iter().any(|(e, _)| e == "restart")
    });
    assert_eq!(bee.stop(), 0);
}
