//! watchbee amendment 1 exit tests (docs/WATCHBEE.md): self-detach, mutual watch, adopt.
//! Temp homes, ephemeral ports, the test-only fake child. Every process started here is stopped.
use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

const EXE: &str = env!("CARGO_BIN_EXE_kore-self");
const OWNER: &str = "tester";
/// guard interval = 60 units
const GUARD_UNITS: u64 = 60;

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

fn setup(home: &Path) {
    std::fs::create_dir_all(home.join(OWNER)).unwrap();
    std::fs::write(home.join("cmd.txt"), "ok").unwrap();
}

fn cmd(home: &Path, port: u16, unit_ms: u64, mode: &str) -> Command {
    let mut c = Command::new(EXE);
    c.args(["--watchbee", mode, "--port", &port.to_string(), "--owner", OWNER])
        .env("KORE_SELF_HOME", home)
        .env("KORE_WATCHBEE_TEST", "1")
        .env("KORE_WATCHBEE_UNIT_MS", unit_ms.to_string())
        .env("KORE_WATCHBEE_FAKE_CMD", home.join("cmd.txt"))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    c
}

fn wait_exit(c: &mut Child, secs: u64) -> i32 {
    let t = Instant::now();
    loop {
        if let Some(st) = c.try_wait().unwrap() {
            return st.code().unwrap_or(-1);
        }
        if t.elapsed() > Duration::from_secs(secs) {
            let _ = c.kill();
            let _ = c.wait();
            panic!("process did not exit");
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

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
        let (Some(ei), Some(pi)) = (
            cols.iter().position(|c| c.starts_with("event:")),
            cols.iter().position(|c| c.starts_with("pid:")),
        ) else {
            std::thread::sleep(Duration::from_millis(20));
            continue;
        };
        return lines
            .map(|l| l.split('\t').collect::<Vec<_>>())
            .filter(|c| c.len() > ei.max(pi))
            .map(|c| (c[ei].to_string(), c[pi].parse().unwrap_or(-1)))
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

fn ping(port: u16) -> bool {
    let Ok(mut s) = TcpStream::connect_timeout(&([127, 0, 0, 1], port).into(), Duration::from_millis(500)) else { return false };
    let _ = s.set_read_timeout(Some(Duration::from_secs(2)));
    if writeln!(s, "{{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"ping\"}}").is_err() {
        return false;
    }
    let mut line = String::new();
    matches!(BufReader::new(s).read_line(&mut line), Ok(n) if n > 0)
}

fn served(port: u16) -> bool {
    TcpStream::connect_timeout(&([127, 0, 0, 1], port).into(), Duration::from_millis(200)).is_ok()
}

fn read_pid(path: &Path) -> Option<u32> {
    std::fs::read_to_string(path).ok().and_then(|s| s.split_whitespace().next().and_then(|t| t.parse().ok()))
}

fn bee_pid(home: &Path) -> Option<u32> {
    read_pid(&home.join("watchbee.pid"))
}

fn daemon_pid(home: &Path) -> Option<u32> {
    read_pid(&home.join("watchbee_daemon.pid"))
}

fn alive(pid: u32) -> bool {
    #[cfg(windows)]
    {
        let out = Command::new("tasklist").args(["/FI", &format!("PID eq {pid}"), "/NH"]).output().unwrap();
        String::from_utf8_lossy(&out.stdout).contains(&format!(" {pid} "))
    }
    #[cfg(not(windows))]
    {
        match std::fs::read_to_string(format!("/proc/{pid}/stat")) {
            Ok(s) => !matches!(s.rsplit(')').next().and_then(|r| r.trim_start().chars().next()), Some('Z') | Some('X')),
            Err(_) => false,
        }
    }
}

/// Kill a process this test started (directly or through watchbee).
fn kill(pid: u32) {
    #[cfg(windows)]
    let _ = Command::new("taskkill").args(["/F", "/PID", &pid.to_string()]).stdout(Stdio::null()).stderr(Stdio::null()).status();
    #[cfg(not(windows))]
    let _ = Command::new("kill").args(["-9", &pid.to_string()]).status();
}

/// Cleanup guard: kill switch, then force-kill anything still alive that this test started.
struct Cleanup<'a> {
    home: &'a Path,
    pids: Vec<u32>,
}

impl Drop for Cleanup<'_> {
    fn drop(&mut self) {
        let _ = std::fs::write(self.home.join(OWNER).join("controller.txt"), "watchbee = off\n");
        let _ = std::fs::write(self.home.join("cmd.txt"), "crash");
        std::thread::sleep(Duration::from_millis(500));
        let mut all = self.pids.clone();
        all.extend(bee_pid(self.home));
        all.extend(daemon_pid(self.home));
        for p in all {
            if alive(p) {
                kill(p);
            }
        }
    }
}

/// Stop through the kill switch and wait for watchbee + daemon to be gone.
fn stop(home: &Path, port: u16) {
    let (b, d) = (bee_pid(home), daemon_pid(home));
    std::fs::write(home.join(OWNER).join("controller.txt"), "watchbee = off\n").unwrap();
    if let Some(b) = b {
        wait_for("watchbee exit", 20, || !alive(b));
    }
    if let Some(d) = d {
        wait_for("daemon exit", 20, || !alive(d));
    }
    wait_for("port released", 10, || !served(port));
}

#[test]
fn wb_vii_launcher_exits_detached_watchbee_runs() {
    let d = tempfile::tempdir().unwrap();
    let home = d.path();
    setup(home);
    let port = free_port();
    let _c = Cleanup { home, pids: vec![] };
    let mut launcher = cmd(home, port, 10, "--detach").spawn().unwrap();
    let lpid = launcher.id();
    assert_eq!(wait_exit(&mut launcher, 40), 0, "launcher exits 0");
    let b = bee_pid(home).expect("watchbee.pid");
    assert_ne!(b, lpid);
    assert!(alive(b), "detached watchbee keeps running after the launcher exited");
    assert!(events(home).iter().any(|(e, p)| e == "detach" && *p == b as i64));
    wait_for("daemon ping", 20, || ping(port));
    stop(home, port);
    assert_eq!(count(home, "stop"), 1);
}

#[test]
fn wb_viii_ix_watchbee_killed_daemon_respawns_and_adopted_daemon_restarts() {
    let d = tempfile::tempdir().unwrap();
    let home = d.path();
    setup(home);
    let port = free_port();
    let unit_ms = 20u64;
    let mut bee = cmd(home, port, unit_ms, "--foreground").spawn().unwrap();
    let _c = Cleanup { home, pids: vec![bee.id()] };
    wait_for("daemon ping", 20, || ping(port));
    let d1 = daemon_pid(home).unwrap();
    // (viii) kill the watchbee (our own test process)
    let old_bee = bee.id();
    bee.kill().unwrap();
    bee.wait().unwrap();
    let killed = Instant::now();
    wait_for("respawn_watchbee", 30, || count(home, "respawn_watchbee") >= 1);
    let took = killed.elapsed();
    let interval = Duration::from_millis(unit_ms * GUARD_UNITS);
    // within 2 intervals, plus slack for polling the log through a child process
    assert!(took <= interval * 2 + Duration::from_millis(1500), "respawn took {took:?}, interval {interval:?}");
    wait_for("adopt", 20, || events(home).iter().any(|(e, p)| e == "adopt" && *p == d1 as i64));
    let b2 = bee_pid(home).unwrap();
    assert_ne!(b2, old_bee);
    assert!(alive(b2));
    assert_eq!(daemon_pid(home), Some(d1), "daemon pid unchanged");
    assert!(ping(port));
    assert_eq!(count(home, "start"), 1, "no second daemon was started");
    // (ix) kill the (adopted) daemon -> watchbee restarts it
    kill(d1);
    wait_for("daemon restarted", 30, || daemon_pid(home).map(|p| p != d1).unwrap_or(false) && ping(port));
    assert!(count(home, "restart") >= 1);
    assert_eq!(bee_pid(home), Some(b2), "same watchbee");
    stop(home, port);
}

#[test]
fn wb_x_kill_switch_means_no_respawn() {
    let d = tempfile::tempdir().unwrap();
    let home = d.path();
    setup(home);
    let port = free_port();
    let unit_ms = 30u64;
    let mut bee = cmd(home, port, unit_ms, "--foreground").spawn().unwrap();
    let _c = Cleanup { home, pids: vec![bee.id()] };
    wait_for("daemon ping", 20, || ping(port));
    let d1 = daemon_pid(home).unwrap();
    bee.kill().unwrap();
    bee.wait().unwrap();
    std::fs::write(home.join(OWNER).join("controller.txt"), "watchbee = off\n").unwrap();
    std::thread::sleep(Duration::from_millis(unit_ms * GUARD_UNITS * 3));
    assert_eq!(count(home, "respawn_watchbee"), 0);
    assert!(!bee_pid(home).map(alive).unwrap_or(false), "no watchbee runs");
    // the orphaned fake daemon is ours: stop it
    std::fs::write(home.join("cmd.txt"), "crash").unwrap();
    wait_for("fake daemon exit", 20, || !alive(d1));
}

#[test]
fn wb_xi_two_launches_one_watchbee_one_daemon() {
    let d = tempfile::tempdir().unwrap();
    let home = d.path();
    setup(home);
    let port = free_port();
    let _c = Cleanup { home, pids: vec![] };
    let mut a = cmd(home, port, 10, "--detach").spawn().unwrap();
    let mut b = cmd(home, port, 10, "--detach").spawn().unwrap();
    assert_eq!(wait_exit(&mut a, 40), 0);
    assert_eq!(wait_exit(&mut b, 40), 0);
    wait_for("daemon ping", 20, || ping(port));
    std::thread::sleep(Duration::from_millis(500));
    let ev = events(home);
    let n = |k: &str| ev.iter().filter(|(e, _)| e == k).count();
    assert_eq!(n("watchbee_start"), 1, "{ev:?}");
    assert_eq!(n("start"), 1, "{ev:?}");
    assert_eq!(n("detach") + n("already_running"), 2, "{ev:?}");
    stop(home, port);
}
