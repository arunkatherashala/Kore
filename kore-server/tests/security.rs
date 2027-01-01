//! E11 exit tests for kore-server. Loopback + ephemeral ports only.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use kore_server::config::{Auth, ServerConfig};
use kore_server::KoreServer;

const PASS: &str = "t3st-only-pw-9f2c";

fn cfg(args: &[&str], env: &[(&str, &str)]) -> Result<ServerConfig, String> {
    let args: Vec<String> = args.iter().map(|s| s.to_string()).collect();
    ServerConfig::from_sources(&args, |k| {
        env.iter().find(|(n, _)| *n == k).map(|(_, v)| v.to_string())
    })
}

#[test]
fn default_bind_is_loopback() {
    let c = cfg(&[], &[("KORE_SERVER_PASSWORD", PASS)]).unwrap();
    assert_eq!(c.addr.to_string(), "127.0.0.1:5433");
}

#[test]
fn explicit_non_loopback_with_password_is_accepted() {
    let c = cfg(&["--bind", "0.0.0.0:5433"], &[("KORE_SERVER_PASSWORD", PASS)]).unwrap();
    assert!(!c.addr.ip().is_loopback());
}

#[test]
fn missing_auth_fails_closed() {
    let e = cfg(&[], &[]).unwrap_err();
    assert!(e.contains("KORE_SERVER_PASSWORD"), "{e}");
    assert!(cfg(&[], &[("KORE_SERVER_PASSWORD", "")]).is_err());
}

#[test]
fn no_auth_is_loopback_only() {
    assert!(matches!(cfg(&["--insecure-no-auth"], &[]).unwrap().auth, Auth::Disabled));
    for a in ["0.0.0.0:0", "[::]:0", "192.0.2.1:5433"] {
        assert!(cfg(&["--insecure-no-auth", "--bind", a], &[]).is_err(), "{a}");
        assert!(cfg(&["--insecure-no-auth"], &[("KORE_SERVER_ADDR", a)]).is_err(), "{a}");
    }
    assert!(cfg(&["--insecure-no-auth"], &[("KORE_SERVER_PASSWORD", PASS)]).is_err());
}

#[test]
fn bad_arguments_are_rejected_and_secrets_not_echoed() {
    assert!(cfg(&["--nope"], &[("KORE_SERVER_PASSWORD", PASS)]).is_err());
    let c = cfg(&[], &[("KORE_SERVER_PASSWORD", PASS)]).unwrap();
    assert!(!format!("{:?}", c).contains(PASS));
}

// ── wire ────────────────────────────────────────────────────────────────────

async fn start(server: KoreServer) -> std::net::SocketAddr {
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let a = l.local_addr().unwrap();
    tokio::spawn(async move { server.serve(l).await.unwrap() });
    a
}

fn read_msg(s: &mut TcpStream) -> Option<(u8, Vec<u8>)> {
    let mut h = [0u8; 5];
    s.read_exact(&mut h).ok()?;
    let len = i32::from_be_bytes([h[1], h[2], h[3], h[4]]) as usize;
    let mut body = vec![0u8; len - 4];
    s.read_exact(&mut body).ok()?;
    Some((h[0], body))
}

fn send(s: &mut TcpStream, tag: u8, text: &str) {
    let mut m = vec![tag];
    m.extend_from_slice(&((text.len() + 5) as i32).to_be_bytes());
    m.extend_from_slice(text.as_bytes());
    m.push(0);
    s.write_all(&m).unwrap();
}

fn connect(addr: std::net::SocketAddr, user: &str) -> TcpStream {
    let mut s = TcpStream::connect(addr).unwrap();
    s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    let body = format!("user\0{user}\0\0");
    let mut m = ((body.len() + 8) as i32).to_be_bytes().to_vec();
    m.extend_from_slice(&196608i32.to_be_bytes());
    m.extend_from_slice(body.as_bytes());
    s.write_all(&m).unwrap();
    s
}

/// True once ReadyForQuery arrives; false on ErrorResponse or close.
fn ready(s: &mut TcpStream) -> bool {
    while let Some((t, _)) = read_msg(s) {
        match t {
            b'Z' => return true,
            b'E' => return false,
            _ => {}
        }
    }
    false
}

fn login(addr: std::net::SocketAddr, user: &str, pw: &str) -> Option<TcpStream> {
    let mut s = connect(addr, user);
    let (t, body) = read_msg(&mut s)?;
    assert_eq!((t, body), (b'R', 3i32.to_be_bytes().to_vec()), "must ask for a password");
    send(&mut s, b'p', pw);
    if ready(&mut s) { Some(s) } else { None }
}

#[tokio::test(flavor = "multi_thread")]
async fn password_is_checked() {
    let a = start(KoreServer::new("t").with_password(None, PASS)).await;
    tokio::task::spawn_blocking(move || {
        let mut s = login(a, "anyone", PASS).expect("right password");
        send(&mut s, b'Q', "SELECT 1");
        assert!(ready(&mut s) || read_msg(&mut s).is_some());
        assert!(login(a, "anyone", "wrong").is_none());
        assert!(login(a, "anyone", "").is_none());
        assert!(login(a, "anyone", &PASS[..PASS.len() - 1]).is_none());
        assert!(login(a, "anyone", &format!("{PASS}x")).is_none());
    })
    .await
    .unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn configured_user_must_match_and_query_before_password_is_rejected() {
    let a = start(KoreServer::new("t").with_password(Some("alice"), PASS)).await;
    tokio::task::spawn_blocking(move || {
        assert!(login(a, "alice", PASS).is_some());
        assert!(login(a, "mallory", PASS).is_none());
        let mut s = connect(a, "alice");
        read_msg(&mut s).unwrap();
        send(&mut s, b'Q', PASS);
        let mut tags = Vec::new();
        while let Some((t, _)) = read_msg(&mut s) {
            tags.push(t);
        }
        assert!(!tags.contains(&b'T') && !tags.contains(&b'Z'), "{tags:?}");
    })
    .await
    .unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn library_without_auth_refuses_to_serve() {
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    assert!(KoreServer::new("t").serve(l).await.is_err());
}

#[tokio::test(flavor = "multi_thread")]
async fn no_auth_loopback_works() {
    let a = start(KoreServer::new("t").allow_no_auth()).await;
    tokio::task::spawn_blocking(move || assert!(ready(&mut connect(a, "x"))))
        .await
        .unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn bad_startup_length_is_rejected_and_server_survives() {
    let a = start(KoreServer::new("t").with_password(None, PASS)).await;
    tokio::task::spawn_blocking(move || {
        for len in [-1i32, 0, i32::MAX] {
            let mut s = TcpStream::connect(a).unwrap();
            s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
            s.write_all(&len.to_be_bytes()).unwrap();
            s.write_all(&196608i32.to_be_bytes()).unwrap();
            assert!(read_msg(&mut s).is_none());
        }
        assert!(login(a, "u", PASS).is_some());
    })
    .await
    .unwrap();
}

// ── binary ──────────────────────────────────────────────────────────────────

fn command(args: &[&str], env: &[(&str, &str)]) -> Command {
    let mut c = Command::new(env!("CARGO_BIN_EXE_kore-server"));
    for k in ["KORE_SERVER_ADDR", "KORE_SERVER_USER", "KORE_SERVER_PASSWORD"] {
        c.env_remove(k);
    }
    c.args(args).envs(env.iter().copied()).stdout(Stdio::piped()).stderr(Stdio::piped());
    c
}

fn wait(mut c: Child) -> (Option<i32>, String) {
    let t = Instant::now();
    while c.try_wait().unwrap().is_none() {
        if t.elapsed() > Duration::from_secs(10) {
            let _ = c.kill();
            panic!("binary did not refuse to start");
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    let o = c.wait_with_output().unwrap();
    (o.status.code(), String::from_utf8_lossy(&o.stderr).into_owned())
}

#[test]
fn binary_refuses_unsafe_starts() {
    let cases: [(&[&str], &str); 3] = [
        (&[], "127.0.0.1:0"),
        (&[], "0.0.0.0:0"),
        (&["--insecure-no-auth"], "0.0.0.0:0"),
    ];
    for (args, addr) in cases {
        let (code, err) = wait(command(args, &[("KORE_SERVER_ADDR", addr)]).spawn().unwrap());
        assert_eq!(code, Some(2), "{args:?} {addr}: {err}");
        assert!(err.contains("KORE_SERVER_PASSWORD") || err.contains("loopback"), "{err}");
    }
}

#[test]
fn binary_never_logs_the_password() {
    let env = [("KORE_SERVER_ADDR", "127.0.0.1:0"), ("KORE_SERVER_PASSWORD", PASS)];
    let mut child = command(&[], &env).spawn().unwrap();
    let mut err = BufReader::new(child.stderr.take().unwrap());
    let log = Arc::new(Mutex::new(String::new()));
    let mut first = String::new();
    err.read_line(&mut first).unwrap();
    log.lock().unwrap().push_str(&first);
    let addr = first.trim().rsplit(' ').next().unwrap().parse().expect("address in first line");
    let sink = log.clone();
    let reader = std::thread::spawn(move || {
        let mut rest = String::new();
        let _ = err.read_to_string(&mut rest);
        sink.lock().unwrap().push_str(&rest);
    });
    assert!(login(addr, "u", PASS).is_some());
    assert!(login(addr, "u", "wrong-guess-77aa").is_none());
    std::thread::sleep(Duration::from_millis(200));
    child.kill().unwrap();
    child.wait().unwrap();
    reader.join().unwrap();
    let log = log.lock().unwrap();
    assert!(!log.contains(PASS) && !log.contains("wrong-guess-77aa"), "{log}");
}
