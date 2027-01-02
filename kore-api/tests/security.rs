//! E11 exit tests for kore-api. Loopback + ephemeral ports only.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use kore_api::config::Config;

const TOKEN: &str = "t3st-static-token-0123456789";
const SECRET: &str = "t3st-jwt-secret-0123456789-0123456789";
const PASS: &str = "t3st-only-pw-9f2c";

fn cfg(args: &[&str], env: &[(&str, &str)]) -> Result<Config, String> {
    let args: Vec<String> = args.iter().map(|s| s.to_string()).collect();
    Config::from_sources(&args, |k| env.iter().find(|(n, _)| *n == k).map(|(_, v)| v.to_string()))
}

const FULL: [(&str, &str); 3] = [("KORE_API_TOKEN", TOKEN), ("KORE_API_PASSWORD", PASS), ("KORE_JWT_SECRET", SECRET)];

#[test]
fn default_bind_is_loopback() {
    assert_eq!(cfg(&[], &FULL).unwrap().addr.to_string(), "127.0.0.1:8080");
    assert!(!cfg(&["--bind", "0.0.0.0"], &FULL).unwrap().addr.ip().is_loopback());
}

#[test]
fn missing_or_weak_auth_fails_closed() {
    let e = cfg(&[], &[]).unwrap_err();
    assert!(e.contains("KORE_API_TOKEN"), "{e}");
    for env in [
        vec![("KORE_API_TOKEN", "")],
        vec![("KORE_API_TOKEN", "short")],
        vec![("KORE_API_PASSWORD", PASS)],
        vec![("KORE_JWT_SECRET", SECRET)],
        vec![("KORE_API_PASSWORD", PASS), ("KORE_JWT_SECRET", "short")],
    ] {
        assert!(cfg(&[], &env).is_err(), "{:?}", env.iter().map(|e| e.0).collect::<Vec<_>>());
    }
}

#[test]
fn no_auth_is_loopback_only() {
    assert!(cfg(&["--insecure-no-auth"], &[]).is_ok());
    for a in ["0.0.0.0", "::", "192.0.2.1"] {
        assert!(cfg(&["--insecure-no-auth", "--bind", a], &[]).is_err(), "{a}");
        assert!(cfg(&["--insecure-no-auth"], &[("KORE_BIND", a)]).is_err(), "{a}");
    }
    assert!(cfg(&["--insecure-no-auth"], &FULL).is_err());
}

#[test]
fn ldap_selection_is_not_implemented() {
    let mut env = FULL.to_vec();
    env.push(("KORE_LDAP_URL", "ldap://127.0.0.1:1"));
    assert!(cfg(&[], &env).unwrap_err().contains("not implemented"));
}

#[test]
fn wildcard_cors_is_rejected_and_secrets_not_echoed() {
    let mut env = FULL.to_vec();
    env.push(("KORE_CORS_ORIGINS", "*"));
    assert!(cfg(&[], &env).is_err());
    let d = format!("{:?}", cfg(&[], &FULL).unwrap());
    assert!(![TOKEN, SECRET, PASS].iter().any(|s| d.contains(s)), "{d}");
}

// ── HTTP ────────────────────────────────────────────────────────────────────

async fn start(c: Config) -> SocketAddr {
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let a = l.local_addr().unwrap();
    let app = kore_api::app(&c);
    tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
    a
}

/// (status, lower-cased headers, body)
fn http(a: SocketAddr, method: &str, path: &str, headers: &[(&str, &str)], body: &str) -> (u16, String, String) {
    let mut s = TcpStream::connect(a).unwrap();
    s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    let mut req = format!("{method} {path} HTTP/1.1\r\nHost: {a}\r\nConnection: close\r\nContent-Type: application/json\r\nContent-Length: {}\r\n", body.len());
    for (k, v) in headers {
        req.push_str(&format!("{k}: {v}\r\n"));
    }
    req.push_str("\r\n");
    req.push_str(body);
    s.write_all(req.as_bytes()).unwrap();
    let mut out = String::new();
    s.read_to_string(&mut out).unwrap();
    let (head, body) = out.split_once("\r\n\r\n").unwrap();
    let status = head.split(' ').nth(1).unwrap().parse().unwrap();
    (status, head.to_ascii_lowercase(), body.to_string())
}

const TABLE: &str = r#"{"columns":[{"name":"a","type":"i64","values":[1]}]}"#;
const FIT: &str = r#"{"model_type":"linreg","x":[[1.0],[2.0]],"y":[1.0,2.0]}"#;

const ROUTES: [(&str, &str, &str); 7] = [
    ("GET", "/api/v1/tables", ""),
    ("POST", "/api/v1/tables/t", TABLE),
    ("POST", "/api/v1/query", r#"{"sql":"SELECT * FROM t"}"#),
    ("GET", "/api/v1/ml/models", ""),
    ("POST", "/api/v1/ml/fit", FIT),
    ("POST", "/api/v1/ml/predict/0", r#"{"x":[[1.0]]}"#),
    ("DELETE", "/api/v1/ml/models/0", ""),
];

fn bearer(t: &str) -> String {
    format!("Bearer {t}")
}

fn jwt(secret: &str, role: &str) -> String {
    let exp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs() + 600;
    let claims = serde_json::json!({"sub":"x","role":role,"exp":exp,"iat":exp-600,"iss":"kore-api"});
    jsonwebtoken::encode(&Default::default(), &claims, &jsonwebtoken::EncodingKey::from_secret(secret.as_bytes()))
        .unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn every_data_route_needs_a_valid_token() {
    let a = start(cfg(&[], &FULL).unwrap()).await;
    tokio::task::spawn_blocking(move || {
        let forged = jwt("kore-secret-key", "admin");
        for (m, p, b) in ROUTES {
            assert_eq!(http(a, m, p, &[], b).0, 401, "{m} {p} no token");
            for bad in [bearer("nope"), bearer(&TOKEN[1..]), bearer(&forged), TOKEN.to_string()] {
                assert_eq!(http(a, m, p, &[("Authorization", &bad)], b).0, 401, "{m} {p}");
            }
        }
        for (m, p, b) in ROUTES {
            let r = http(a, m, p, &[("Authorization", &bearer(TOKEN))], b);
            assert_eq!(r.0, 200, "{m} {p}: {}", r.2);
        }
        assert_eq!(http(a, "GET", "/health", &[], "").0, 200);
    })
    .await
    .unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn login_needs_the_configured_password() {
    let a = start(cfg(&[], &FULL).unwrap()).await;
    let token_only = start(cfg(&[], &[("KORE_API_TOKEN", TOKEN)]).unwrap()).await;
    tokio::task::spawn_blocking(move || {
        let post = |a, b: String| http(a, "POST", "/auth/login", &[], &b);
        let body = |u: &str, p: &str| serde_json::json!({"username":u,"password":p}).to_string();
        for (u, p) in [("admin", ""), ("admin", "wrong"), ("user", PASS), ("viewer", PASS)] {
            assert_eq!(post(a, body(u, p)).0, 401, "{u}");
        }
        assert_eq!(post(token_only, body("admin", PASS)).0, 401);
        let r = post(a, body("admin", PASS));
        assert_eq!(r.0, 200, "{}", r.2);
        let v: serde_json::Value = serde_json::from_str(&r.2).unwrap();
        let t = bearer(v["token"].as_str().unwrap());
        assert_eq!(http(a, "GET", "/api/v1/tables", &[("Authorization", &t)], "").0, 200);
    })
    .await
    .unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn roles_are_enforced() {
    let a = start(cfg(&[], &FULL).unwrap()).await;
    tokio::task::spawn_blocking(move || {
        let call = |role: &str, i: usize| {
            let (m, p, b) = ROUTES[i];
            http(a, m, p, &[("Authorization", &bearer(&jwt(SECRET, role)))], b).0
        };
        assert_eq!(call("viewer", 0), 200);
        for i in [1, 4, 6] {
            assert_eq!(call("viewer", i), 403, "route {i}");
        }
        assert_eq!(call("user", 1), 200);
        assert_eq!(call("user", 6), 403);
        assert_eq!(call("root", 0), 403);
    })
    .await
    .unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn ldap_login_route_is_not_implemented() {
    let a = start(cfg(&[], &FULL).unwrap()).await;
    tokio::task::spawn_blocking(move || {
        let r = http(a, "POST", "/auth/ldap-login", &[], r#"{"username":"a","password":"b"}"#);
        assert_eq!(r.0, 501);
        assert!(r.2.contains("not implemented"), "{}", r.2);
    })
    .await
    .unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn cors_is_closed_by_default_and_explicit_when_configured() {
    let a = start(cfg(&[], &FULL).unwrap()).await;
    let mut env = FULL.to_vec();
    env.push(("KORE_CORS_ORIGINS", "http://app.example"));
    let b = start(cfg(&[], &env).unwrap()).await;
    tokio::task::spawn_blocking(move || {
        let pre = |a, o: &str| {
            http(a, "OPTIONS", "/api/v1/tables", &[("Origin", o), ("Access-Control-Request-Method", "GET")], "").1
        };
        let h = http(a, "GET", "/health", &[("Origin", "http://evil.example")], "").1;
        assert!(!h.contains("access-control-allow-origin"), "{h}");
        assert!(!pre(a, "http://evil.example").contains("access-control-allow-origin"));
        assert!(pre(b, "http://app.example").contains("access-control-allow-origin: http://app.example"));
        assert!(!pre(b, "http://evil.example").contains("access-control-allow-origin"));
    })
    .await
    .unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn no_auth_loopback_serves_without_token() {
    let a = start(cfg(&["--insecure-no-auth"], &[]).unwrap()).await;
    tokio::task::spawn_blocking(move || assert_eq!(http(a, "GET", "/api/v1/tables", &[], "").0, 200)).await.unwrap();
}

// ── binary ──────────────────────────────────────────────────────────────────

fn command(args: &[&str], env: &[(&str, &str)]) -> Command {
    let mut c = Command::new(env!("CARGO_BIN_EXE_kore-api"));
    for k in [
        "KORE_BIND",
        "KORE_PORT",
        "KORE_API_TOKEN",
        "KORE_API_USER",
        "KORE_API_PASSWORD",
        "KORE_JWT_SECRET",
        "KORE_LDAP_URL",
        "KORE_CORS_ORIGINS",
    ] {
        c.env_remove(k);
    }
    c.env("KORE_PORT", "0");
    c.args(args).envs(env.iter().copied()).stdout(Stdio::piped()).stderr(Stdio::piped());
    c
}

fn refused(mut c: Child) -> String {
    let t = Instant::now();
    while c.try_wait().unwrap().is_none() {
        if t.elapsed() > Duration::from_secs(10) {
            let _ = c.kill();
            panic!("binary did not refuse to start");
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    let o = c.wait_with_output().unwrap();
    assert_eq!(o.status.code(), Some(2));
    String::from_utf8_lossy(&o.stderr).into_owned()
}

#[test]
fn binary_refuses_unsafe_starts() {
    assert!(refused(command(&[], &[]).spawn().unwrap()).contains("KORE_API_TOKEN"));
    assert!(refused(command(&["--bind", "0.0.0.0"], &[]).spawn().unwrap()).contains("KORE_API_TOKEN"));
    let e = refused(command(&["--insecure-no-auth", "--bind", "0.0.0.0"], &[]).spawn().unwrap());
    assert!(e.contains("loopback"), "{e}");
    let mut env = FULL.to_vec();
    env.push(("KORE_LDAP_URL", "ldap://127.0.0.1:1"));
    assert!(refused(command(&[], &env).spawn().unwrap()).contains("not implemented"));
}

#[test]
fn binary_never_logs_credentials() {
    let mut child = command(&[], &FULL).spawn().unwrap();
    let mut out = BufReader::new(child.stdout.take().unwrap());
    let mut first = String::new();
    out.read_line(&mut first).unwrap();
    let addr: SocketAddr = first.trim().rsplit("http://").next().unwrap().parse().expect("address in first line");
    assert!(addr.ip().is_loopback());
    let body = serde_json::json!({"username":"admin","password":PASS}).to_string();
    assert_eq!(http(addr, "POST", "/auth/login", &[], &body).0, 200);
    assert_eq!(http(addr, "GET", "/api/v1/tables", &[("Authorization", &bearer(TOKEN))], "").0, 200);
    child.kill().unwrap();
    let mut log = first;
    out.read_to_string(&mut log).unwrap();
    child.stderr.take().unwrap().read_to_string(&mut log).unwrap();
    child.wait().unwrap();
    assert!(![TOKEN, SECRET, PASS].iter().any(|s| log.contains(s)), "log leaked a credential");
}
