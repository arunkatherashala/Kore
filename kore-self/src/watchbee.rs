//! watchbee — the brain's own supervisor (docs/WATCHBEE.md).
//!
//! `kore-self --watchbee [--port 7981] [--owner <name>]` (alias `--supervise`): keeps one brain daemon
//! running on 127.0.0.1, restarts it with backoff, refuses binaries whose hash differs from
//! `<home>/<owner>/brain.lock`, holds a single-instance lock, and stops on `watchbee = off`.
//! Logs are typed rows in `<home>/watchbee_log.kore` plus a short text line in `<home>/watchbee.log`.

use serde_json::json;
use std::io::{BufRead, BufReader, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

pub const DEFAULT_PORT: u16 = 7981;
const TEST_ENV: &str = "KORE_WATCHBEE_TEST";

/// Controller keys watchbee reads (the being's controller parser accepts them as on|off).
fn is_key(k: &str) -> bool {
    k == "watchbee" || k == "supervisor"
}

fn test_mode() -> bool {
    std::env::var(TEST_ENV).map(|v| v == "1").unwrap_or(false)
}

/// One time unit: 1 s; in test mode `KORE_WATCHBEE_UNIT_MS` (default 10 ms).
fn unit() -> Duration {
    if test_mode() {
        let ms = std::env::var("KORE_WATCHBEE_UNIT_MS").ok().and_then(|s| s.parse().ok()).unwrap_or(10u64);
        Duration::from_millis(ms.max(1))
    } else {
        Duration::from_secs(1)
    }
}

const BACKOFF_UNITS: [u32; 4] = [5, 10, 30, 60];
const HEALTHY_RESET_UNITS: u32 = 600;
const WAIT_UNITS: u32 = 60;
const GRACE_UNITS: u32 = 30;
const HEALTH_FAILS: u32 = 3;

struct Log {
    kore: PathBuf,
    text: PathBuf,
}

impl Log {
    fn ev(&self, event: &str, detail: &str, pid: i64, code: i64, delay_ms: i64) {
        let secs = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0);
        let ts = crate::live::table::ts_text(secs);
        let row = json!({"ts": ts, "event": event, "detail": detail, "pid": pid, "code": code, "delay_ms": delay_ms});
        // a reader holding the file open can make the replace fail on Windows: retry briefly
        for _ in 0..25 {
            if crate::kore_rows::append(&self.kore, row.clone()).is_ok() {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(&self.text) {
            let _ = writeln!(f, "{ts} {event} {detail} pid={pid} code={code} delay_ms={delay_ms}");
        }
        eprintln!("[watchbee] {event} {detail}");
    }
}

/// Is a process with this PID alive?
pub fn pid_alive(pid: u32) -> bool {
    if pid == 0 {
        return false;
    }
    #[cfg(windows)]
    {
        #[link(name = "kernel32")]
        extern "system" {
            fn OpenProcess(access: u32, inherit: i32, pid: u32) -> *mut core::ffi::c_void;
            fn GetExitCodeProcess(h: *mut core::ffi::c_void, code: *mut u32) -> i32;
            fn CloseHandle(h: *mut core::ffi::c_void) -> i32;
        }
        // SAFETY: plain Win32 calls on a handle we own and close.
        unsafe {
            let h = OpenProcess(0x1000, 0, pid);
            if h.is_null() {
                return false;
            }
            let mut code = 0u32;
            let ok = GetExitCodeProcess(h, &mut code);
            CloseHandle(h);
            ok != 0 && code == 259
        }
    }
    #[cfg(not(windows))]
    {
        Path::new(&format!("/proc/{pid}")).exists()
    }
}

/// The single-instance lock: exclusive OS lock on `watchbee.lock`, PID in `watchbee.pid`.
struct InstanceLock {
    _file: std::fs::File,
}

fn take_lock(home: &Path, log: &Log) -> Result<InstanceLock, String> {
    let lock_path = home.join("watchbee.lock");
    let pid_path = home.join("watchbee.pid");
    let f = std::fs::OpenOptions::new().create(true).read(true).write(true).truncate(false).open(&lock_path)
        .map_err(|e| format!("{}: {e}", lock_path.display()))?;
    if f.try_lock().is_err() {
        let other = std::fs::read_to_string(&pid_path).ok().and_then(|s| s.trim().parse::<i64>().ok()).unwrap_or(0);
        log.ev("lock_held", "another watchbee holds the lock", other, 0, 0);
        return Err("another watchbee holds the lock".into());
    }
    let me = std::process::id();
    if let Some(old) = std::fs::read_to_string(&pid_path).ok().and_then(|s| s.trim().parse::<u32>().ok()) {
        if old != me && pid_alive(old) {
            log.ev("lock_held", "pid file names a live process", old as i64, 0, 0);
            return Err("another watchbee is alive".into());
        }
        if old != me {
            log.ev("stale_takeover", "pid file named a dead process", old as i64, 0, 0);
        }
    }
    std::fs::write(&pid_path, me.to_string()).map_err(|e| format!("{}: {e}", pid_path.display()))?;
    Ok(InstanceLock { _file: f })
}

/// `watchbee = off` or `supervisor = off` in the owner's controller.txt.
fn kill_switch(owner_dir: &Path) -> bool {
    let Ok(t) = std::fs::read_to_string(owner_dir.join("controller.txt")) else { return false };
    t.lines().any(|l| {
        let l = l.split('#').next().unwrap_or("");
        let mut it = l.splitn(2, '=');
        let (k, v) = (it.next().unwrap_or("").trim(), it.next().unwrap_or("").trim());
        is_key(k) && v == "off"
    })
}

/// Which binary to start: brain.lock's binary if present (hash must match), else this binary.
fn resolve_binary(owner_dir: &Path) -> Result<PathBuf, String> {
    let lock = owner_dir.join("brain.lock");
    let Ok(t) = std::fs::read_to_string(&lock) else {
        return std::env::current_exe().map_err(|e| e.to_string());
    };
    let mut bin = None;
    let mut sha = None;
    for l in t.lines() {
        let mut it = l.splitn(2, '=');
        match (it.next().map(str::trim), it.next().map(str::trim)) {
            (Some("binary"), Some(v)) => bin = Some(PathBuf::from(v)),
            (Some("sha256"), Some(v)) => sha = Some(v.to_ascii_lowercase()),
            _ => {}
        }
    }
    let (Some(bin), Some(sha)) = (bin, sha) else { return Err("brain.lock needs binary = and sha256 =".into()) };
    let bytes = std::fs::read(&bin).map_err(|e| format!("{}: {e}", bin.display()))?;
    use sha2::Digest;
    let got = format!("{:x}", sha2::Sha256::digest(&bytes));
    if got != sha {
        return Err(format!("sha256 of {} is {got}, brain.lock says {sha}", bin.display()));
    }
    Ok(bin)
}

/// Free only if nothing answers on 127.0.0.1 and the port can be bound on both 127.0.0.1 and 0.0.0.0.
/// (On Windows a 127.0.0.1 bind can succeed while another process listens on 0.0.0.0, so the bind
/// alone is not enough.)
pub(crate) fn port_free(port: u16) -> bool {
    let addr = SocketAddr::from(([127, 0, 0, 1], port));
    if TcpStream::connect_timeout(&addr, Duration::from_millis(300)).is_ok() {
        return false;
    }
    let local = TcpListener::bind(("127.0.0.1", port));
    if local.is_err() {
        return false;
    }
    drop(local);
    TcpListener::bind(("0.0.0.0", port)).is_ok()
}

#[cfg(test)]
mod port_tests {
    use super::*;

    #[test]
    fn port_taken_on_all_interfaces_is_not_free() {
        let l = TcpListener::bind(("0.0.0.0", 0)).unwrap();
        let port = l.local_addr().unwrap().port();
        assert!(!port_free(port), "a 0.0.0.0 listener must make the port busy");
        drop(l);
    }

    #[test]
    fn port_taken_on_loopback_is_not_free() {
        let l = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = l.local_addr().unwrap().port();
        assert!(!port_free(port));
        drop(l);
    }
}

/// Health: the daemon answers one JSON-RPC ping line on 127.0.0.1.
fn ping(port: u16, timeout: Duration) -> bool {
    let addr = SocketAddr::from(([127, 0, 0, 1], port));
    let Ok(mut s) = TcpStream::connect_timeout(&addr, timeout) else { return false };
    let _ = s.set_read_timeout(Some(timeout));
    let _ = s.set_write_timeout(Some(timeout));
    if writeln!(s, "{}", json!({"jsonrpc": "2.0", "id": 1, "method": "ping"})).is_err() {
        return false;
    }
    let mut line = String::new();
    matches!(BufReader::new(s).read_line(&mut line), Ok(n) if n > 0)
}

fn spawn_child(bin: &Path, owner: &str, port: u16, home: &Path) -> std::io::Result<Child> {
    let mut cmd = Command::new(bin);
    match std::env::var("KORE_WATCHBEE_FAKE_CMD").ok().filter(|_| test_mode()) {
        Some(file) => { cmd.args(["--watchbee-fake-child", &port.to_string(), &file]); }
        None => { cmd.args([owner, "live", &port.to_string()]); }
    }
    let err = std::fs::OpenOptions::new().create(true).append(true).open(home.join("watchbee_child.log"));
    cmd.env(crate::memory_safety::WATCHBEE_MANAGED_ENV, "1"); // docs/MEMORY_SAFETY.md rule 5
    cmd.stdin(Stdio::null()).stdout(Stdio::null());
    match err {
        Ok(f) => { cmd.stderr(f); }
        Err(_) => { cmd.stderr(Stdio::null()); }
    }
    cmd.spawn()
}

fn stop_child(child: &mut Child) {
    let _ = child.kill();
    let _ = child.wait();
}

/// Run watchbee until the kill switch. Exit code: 0 stopped by the kill switch, 4 lock held, 2 setup error.
pub fn run(owner: &str, port: u16) -> i32 {
    let home = crate::safety::data_root();
    let owner_dir = crate::safety::owner_dir(owner);
    if let Err(e) = std::fs::create_dir_all(&owner_dir) {
        eprintln!("[watchbee] {}: {e}", owner_dir.display());
        return 2;
    }
    let log = Log { kore: home.join("watchbee_log.kore"), text: home.join("watchbee.log") };
    let _lock = match take_lock(&home, &log) {
        Ok(l) => l,
        Err(_) => return 4,
    };
    let u = unit();
    let tick = u;
    let mut child: Option<(Child, Instant)> = None;
    let mut backoff_i = 0usize;
    let mut next_start = Instant::now();
    let mut health_fails = 0u32;
    let mut refused = false;
    log.ev("watchbee_start", &format!("owner={owner} port={port}"), std::process::id() as i64, 0, 0);

    loop {
        if kill_switch(&owner_dir) {
            let pid = child.as_ref().map(|(c, _)| c.id() as i64).unwrap_or(0);
            if let Some((mut c, _)) = child.take() {
                stop_child(&mut c);
            }
            log.ev("stop", "kill switch in controller.txt", pid, 0, 0);
            return 0;
        }
        let now = Instant::now();
        let mut restart_reason: Option<(String, i64)> = None;
        if let Some((c, started)) = child.as_mut() {
            let pid = c.id() as i64;
            match c.try_wait() {
                Ok(Some(st)) => {
                    let code = st.code().unwrap_or(-1) as i64;
                    log.ev("exit", "child exited", pid, code, 0);
                    restart_reason = Some(("exit".into(), code));
                }
                Ok(None) => {
                    let up = now.duration_since(*started);
                    if up >= u * GRACE_UNITS {
                        if ping(port, (u * 2).clamp(Duration::from_millis(200), Duration::from_secs(5))) {
                            health_fails = 0;
                            if up >= u * HEALTHY_RESET_UNITS {
                                backoff_i = 0;
                            }
                        } else {
                            health_fails += 1;
                            if health_fails >= HEALTH_FAILS {
                                log.ev("health_fail", "no ping answer", pid, 0, 0);
                                restart_reason = Some(("health".into(), 0));
                            }
                        }
                    }
                }
                Err(e) => {
                    log.ev("exit", &format!("wait error: {e}"), pid, -1, 0);
                    restart_reason = Some(("wait_error".into(), -1));
                }
            }
        }
        if let Some((why, code)) = restart_reason {
            let (mut c, started) = child.take().expect("child");
            let pid = c.id() as i64;
            stop_child(&mut c);
            if now.duration_since(started) >= u * HEALTHY_RESET_UNITS {
                backoff_i = 0;
            }
            let units = BACKOFF_UNITS[backoff_i.min(BACKOFF_UNITS.len() - 1)];
            backoff_i += 1;
            let delay = u * units;
            log.ev("backoff", &format!("restart after {units} s (units) because {why}"), pid, code, delay.as_millis() as i64);
            next_start = Instant::now() + delay;
            health_fails = 0;
        }
        if child.is_none() && Instant::now() >= next_start {
            match resolve_binary(&owner_dir) {
                Err(e) => {
                    if !refused {
                        log.ev("hash_refusal", &e, 0, 0, 0);
                    }
                    refused = true;
                    next_start = Instant::now() + u * WAIT_UNITS;
                }
                Ok(bin) => {
                    refused = false;
                    if !port_free(port) {
                        log.ev("port_wait", &format!("127.0.0.1:{port} is served by another process"), 0, 0, (u * WAIT_UNITS).as_millis() as i64);
                        next_start = Instant::now() + u * WAIT_UNITS;
                    } else {
                        match spawn_child(&bin, owner, port, &home) {
                            Ok(c) => {
                                let ev = if backoff_i > 0 { "restart" } else { "start" };
                                log.ev(ev, &bin.display().to_string(), c.id() as i64, 0, 0);
                                child = Some((c, Instant::now()));
                            }
                            Err(e) => {
                                log.ev("exit", &format!("cannot start: {e}"), 0, -1, 0);
                                let units = BACKOFF_UNITS[backoff_i.min(BACKOFF_UNITS.len() - 1)];
                                backoff_i += 1;
                                next_start = Instant::now() + u * units;
                            }
                        }
                    }
                }
            }
        }
        std::thread::sleep(tick);
    }
}

/// Test-only fake child (honoured only with KORE_WATCHBEE_TEST=1): serves pings on 127.0.0.1:<port> and
/// obeys `cmd_file`: `crash` exits 3, `hang` keeps running without answering, anything else answers.
pub fn fake_child(port: u16, cmd_file: &str) -> i32 {
    if !test_mode() {
        eprintln!("[watchbee] fake child is test-only");
        return 2;
    }
    let read_cmd = || std::fs::read_to_string(cmd_file).unwrap_or_default().trim().to_string();
    if read_cmd() == "crash" {
        return 3;
    }
    let Ok(listener) = TcpListener::bind(("127.0.0.1", port)) else { return 5 };
    let _ = listener.set_nonblocking(true);
    loop {
        match read_cmd().as_str() {
            "crash" => return 3,
            _ => {}
        }
        if let Ok((s, _)) = listener.accept() {
            if read_cmd() != "hang" {
                let _ = s.set_nonblocking(false);
                let mut r = BufReader::new(s.try_clone().expect("clone"));
                let mut line = String::new();
                let _ = r.read_line(&mut line);
                let mut w = s;
                let _ = writeln!(w, "{}", json!({"jsonrpc": "2.0", "id": 1, "result": {}}));
            } else {
                std::mem::forget(s);
            }
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}
