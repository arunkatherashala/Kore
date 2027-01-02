use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{channel, Receiver};
use std::time::Duration;

const BIN: &str = env!("CARGO_BIN_EXE_kore-mcp");

fn fixtures() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures")
}

fn temp_root(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("kore_mcp_{}_{}", tag, std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    for f in ["t.csv", "n.ndjson"] {
        std::fs::copy(fixtures().join(f), d.join(f)).unwrap();
    }
    std::fs::canonicalize(&d).unwrap()
}

struct Mcp {
    child: Child,
    stdin: ChildStdin,
    rx: Receiver<String>,
    next: i64,
}

impl Mcp {
    fn start(root: &Path) -> Mcp {
        let mut child = Command::new(BIN)
            .arg("--root")
            .arg(root)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let stdin = child.stdin.take().unwrap();
        let out = child.stdout.take().unwrap();
        let (tx, rx) = channel();
        std::thread::spawn(move || {
            for l in BufReader::new(out).lines() {
                match l {
                    Ok(l) => {
                        if tx.send(l).is_err() {
                            break;
                        }
                    }
                    Err(_) => break,
                }
            }
        });
        Mcp { child, stdin, rx, next: 1 }
    }
    fn raw(&mut self, line: &str) -> Value {
        writeln!(self.stdin, "{line}").unwrap();
        self.stdin.flush().unwrap();
        let l = self.rx.recv_timeout(Duration::from_secs(5)).expect("no response within 5s (hang?)");
        serde_json::from_str(&l).expect("response is JSON")
    }
    fn rpc(&mut self, method: &str, params: Value) -> Value {
        let id = self.next;
        self.next += 1;
        self.raw(&json!({"jsonrpc":"2.0","id":id,"method":method,"params":params}).to_string())
    }
    fn call(&mut self, tool: &str, args: Value) -> Value {
        self.rpc("tools/call", json!({"name": tool, "arguments": args}))
    }
    /// Parsed payload of a successful tool call.
    fn ok(&mut self, tool: &str, args: Value) -> Value {
        let r = self.call(tool, args);
        assert!(r.get("error").is_none() && r["result"]["isError"].is_null(), "tool error: {r}");
        serde_json::from_str(r["result"]["content"][0]["text"].as_str().unwrap()).unwrap()
    }
}
impl Drop for Mcp {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn is_error(r: &Value) -> bool {
    r.get("error").is_some() || r["result"]["isError"] == json!(true)
}

fn load_both(m: &mut Mcp) {
    m.ok("kore_load_csv", json!({"path":"t.csv","table":"t"}));
    m.ok("kore_load_ndjson", json!({"path":"n.ndjson","table":"n"}));
}

fn close(a: &Value, b: &Value) -> bool {
    match (a.as_f64(), b.as_f64()) {
        (Some(x), Some(y)) => (x - y).abs() <= 1e-9 * x.abs().max(y.abs()).max(1.0),
        _ => a == b,
    }
}

/// Row multiset equality: sort both by their rendered form with floats rounded
/// to 9 significant digits, then compare with float tolerance.
fn rows_equal(got: &Value, exp: &Value) -> bool {
    let key = |r: &Value| -> String {
        r.as_array()
            .unwrap()
            .iter()
            .map(|x| match x.as_f64() {
                Some(f) => format!("{:.8e}", f),
                None => x.to_string(),
            })
            .collect::<Vec<_>>()
            .join("|")
    };
    let mut g: Vec<&Value> = got.as_array().unwrap().iter().collect();
    let mut e: Vec<&Value> = exp.as_array().unwrap().iter().collect();
    g.sort_by_key(|r| key(r));
    e.sort_by_key(|r| key(r));
    g.len() == e.len()
        && g.iter().zip(&e).all(|(a, b)| {
            let (a, b) = (a.as_array().unwrap(), b.as_array().unwrap());
            a.len() == b.len() && a.iter().zip(b).all(|(p, q)| close(p, q))
        })
}

#[test]
fn ii_handshake_and_tools() {
    let root = temp_root("ii");
    let mut m = Mcp::start(&root);
    let init = m.rpc(
        "initialize",
        json!({"protocolVersion":"2024-11-05","capabilities":{},"clientInfo":{"name":"t","version":"1"}}),
    );
    assert_eq!(init["result"]["serverInfo"]["name"], "kore-mcp");
    m.stdin.write_all(b"{\"jsonrpc\":\"2.0\",\"method\":\"notifications/initialized\"}\n").unwrap();
    let list = m.rpc("tools/list", json!({}));
    assert!(list["result"]["tools"].as_array().unwrap().len() >= 5);
    let r = m.ok("kore_load_csv", json!({"path":"t.csv","table":"t"}));
    assert_eq!(r["rows_loaded"], 200);
    let r = m.ok("kore_load_ndjson", json!({"path":"n.ndjson","table":"n"}));
    assert_eq!(r["rows_loaded"], 200);
    let l = m.ok("kore_list_tables", json!({}));
    assert_eq!(l["count"], 2);
    let s = m.ok("kore_schema", json!({"table":"t"}));
    assert_eq!(s["columns"].as_array().unwrap().len(), 4);
    assert_eq!(s["columns"][3]["nulls"], 11);
    let q = m.ok("kore_query", json!({"sql":"SELECT COUNT(*) FROM t"}));
    assert_eq!(q["rows"][0][0], 200);
    assert_eq!(q["truncated"], false);
}

#[test]
fn ii_queries_match_duckdb() {
    let root = temp_root("duck");
    let mut m = Mcp::start(&root);
    load_both(&mut m);
    let expected: Value =
        serde_json::from_str(&std::fs::read_to_string(fixtures().join("expected.json")).unwrap()).unwrap();
    let mut pass = 0;
    let mut fails = vec![];
    for e in expected.as_array().unwrap() {
        let sql = e["sql"].as_str().unwrap();
        let r = m.call("kore_query", json!({"sql": sql}));
        if is_error(&r) {
            fails.push(format!("{sql} -> {r}"));
            continue;
        }
        let got: Value = serde_json::from_str(r["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
        if rows_equal(&got["rows"], &e["rows"]) {
            pass += 1;
        } else {
            fails.push(format!("{sql}\n got {}\n exp {}", got["rows"], e["rows"]));
        }
    }
    eprintln!("duckdb equal: {pass}/{}", expected.as_array().unwrap().len());
    for f in &fails {
        eprintln!("FAIL {f}");
    }
    assert!(pass >= 10, "only {pass} queries equal DuckDB");
}

#[test]
fn iii_errors_do_not_crash() {
    let root = temp_root("iii");
    let mut m = Mcp::start(&root);
    load_both(&mut m);
    assert!(is_error(&m.call("kore_query", json!({"sql":"SELEC nonsense FROM"}))));
    assert!(is_error(&m.call("kore_query", json!({"sql":"SELECT * FROM no_such_table"}))));
    assert!(is_error(&m.call("kore_load_csv", json!({"path":"missing.csv","table":"x"}))));
    let r = m.call("no_such_tool", json!({}));
    assert!(r.get("error").is_some(), "unknown tool must be a JSON-RPC error: {r}");
    let r = m.raw("{this is not json");
    assert_eq!(r["error"]["code"], -32700);
    assert!(is_error(&m.rpc("nope/method", json!({}))));
    let r = m.raw("[1,2,3]");
    assert!(r.get("error").is_some());
    assert!(is_error(&m.call("kore_schema", json!({}))));
    let q = m.ok("kore_query", json!({"sql":"SELECT COUNT(*) FROM t"}));
    assert_eq!(q["rows"][0][0], 200);
}

#[test]
fn iv_root_confinement() {
    let base = temp_root("iv");
    let root = base.join("sandbox");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::copy(base.join("t.csv"), root.join("in.csv")).unwrap();
    let outside = base.join("t.csv");
    let mut m = Mcp::start(&root);
    assert_eq!(m.ok("kore_load_csv", json!({"path":"in.csv","table":"a"}))["rows_loaded"], 200);
    let abs_in = root.join("in.csv");
    assert_eq!(m.ok("kore_load_csv", json!({"path":abs_in.to_str().unwrap(),"table":"b"}))["rows_loaded"], 200);
    assert!(
        is_error(&m.call("kore_load_csv", json!({"path":outside.to_str().unwrap(),"table":"c"}))),
        "absolute outside"
    );
    assert!(is_error(&m.call("kore_load_csv", json!({"path":"../t.csv","table":"d"}))), "dotdot");
    assert!(is_error(&m.call("kore_load_ndjson", json!({"path":"../n.ndjson","table":"e"}))), "dotdot ndjson");
    let tables = m.ok("kore_list_tables", json!({}));
    assert_eq!(tables["count"], 2, "refused loads must not register tables");
    let link = root.join("link.csv");
    #[cfg(unix)]
    let made = std::os::unix::fs::symlink(&outside, &link).is_ok();
    #[cfg(windows)]
    let made = std::os::windows::fs::symlink_file(&outside, &link).is_ok();
    if made {
        assert!(is_error(&m.call("kore_load_csv", json!({"path":"link.csv","table":"f"}))), "symlink escape");
    } else {
        eprintln!("SKIPPED symlink check: OS refused to create a symlink");
    }
}

#[test]
fn iv_default_root_is_cwd() {
    let root = temp_root("cwd");
    let mut child = Command::new(BIN)
        .current_dir(&root)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let mut out = BufReader::new(child.stdout.take().unwrap());
    writeln!(stdin, "{}", json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"kore_load_csv","arguments":{"path":"t.csv","table":"t"}}})).unwrap();
    writeln!(stdin, "{}", json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"kore_load_csv","arguments":{"path":"../x.csv","table":"t"}}})).unwrap();
    let mut a = String::new();
    out.read_line(&mut a).unwrap();
    let mut b = String::new();
    out.read_line(&mut b).unwrap();
    let _ = child.kill();
    let _ = child.wait();
    assert!(a.contains("rows_loaded"), "{a}");
    assert!(is_error(&serde_json::from_str(&b).unwrap()), "{b}");
}

fn free_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port()
}

fn http_post(addr: &str, token: Option<&str>, body: &str) -> (String, String) {
    let mut s = std::net::TcpStream::connect(addr).unwrap();
    s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    let auth = token.map(|t| format!("Authorization: Bearer {t}\r\n")).unwrap_or_default();
    write!(s, "POST / HTTP/1.1\r\nHost: x\r\n{auth}Content-Length: {}\r\n\r\n{body}", body.len()).unwrap();
    let mut resp = String::new();
    s.read_to_string(&mut resp).unwrap();
    let (h, b) = resp.split_once("\r\n\r\n").unwrap_or((&resp, ""));
    (h.lines().next().unwrap_or("").to_string(), b.to_string())
}

fn wait_listen(addr: &str) {
    for _ in 0..100 {
        if std::net::TcpStream::connect(addr).is_ok() {
            return;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    panic!("server did not listen on {addr}");
}

fn spawn_http(root: &Path, port: u16, bind: Option<&str>, token: Option<&str>) -> Child {
    let mut c = Command::new(BIN);
    c.arg("--root").arg(root).arg("--http").arg(port.to_string());
    if let Some(b) = bind {
        c.arg("--bind").arg(b);
    }
    match token {
        Some(t) => {
            c.env("KORE_MCP_TOKEN", t);
        }
        None => {
            c.env_remove("KORE_MCP_TOKEN");
        }
    }
    c.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn().unwrap()
}

#[test]
fn v_http_loopback_only() {
    let root = temp_root("http");
    let port = free_port();
    let mut child = spawn_http(&root, port, None, None);
    let addr = format!("127.0.0.1:{port}");
    wait_listen(&addr);
    let (st, body) = http_post(&addr, None, &json!({"jsonrpc":"2.0","id":1,"method":"tools/list"}).to_string());
    // The listener must not be reachable through this host's non-loopback names.
    let mut non_loop_reachable = false;
    if let Ok(host) = std::env::var("COMPUTERNAME") {
        if let Ok(it) = std::net::ToSocketAddrs::to_socket_addrs(&(host.as_str(), port)) {
            for a in it {
                if !a.ip().is_loopback()
                    && a.is_ipv4()
                    && std::net::TcpStream::connect_timeout(&a, Duration::from_millis(500)).is_ok()
                {
                    non_loop_reachable = true;
                }
            }
        }
    }
    let _ = child.kill();
    let _ = child.wait();
    assert!(st.contains("200"), "{st}");
    assert!(body.contains("kore_query"), "{body}");
    assert!(!non_loop_reachable, "server reachable on a non-loopback address");
}

#[test]
fn v_http_refuses_nonloopback_without_token() {
    let root = temp_root("http2");
    let port = free_port();
    let mut c = spawn_http(&root, port, Some("0.0.0.0"), None);
    let st = c.wait().unwrap();
    assert_eq!(st.code(), Some(2), "must refuse 0.0.0.0 without a token");
}

#[test]
fn v_http_token_required_when_given() {
    let root = temp_root("http3");
    let port = free_port();
    let mut child = spawn_http(&root, port, Some("127.0.0.1"), Some("s3cret-test"));
    let addr = format!("127.0.0.1:{port}");
    wait_listen(&addr);
    let body = json!({"jsonrpc":"2.0","id":1,"method":"tools/list"}).to_string();
    let none = http_post(&addr, None, &body).0;
    let bad = http_post(&addr, Some("wrong"), &body).0;
    let good = http_post(&addr, Some("s3cret-test"), &body).0;
    // the refusal must arrive even when the server has not read the body (no connection reset)
    let big = "x".repeat(300_000);
    let refused: Vec<String> = (0..20).map(|_| http_post(&addr, Some("wrong"), &big).0).collect();
    let _ = child.kill();
    let _ = child.wait();
    assert!(none.contains("401") && bad.contains("401"), "{none} / {bad}");
    assert!(refused.iter().all(|r| r.contains("401")), "{refused:?}");
    assert!(good.contains("200"), "{good}");
}

#[test]
fn v_nonloopback_with_token_passes_policy() {
    // With a token the policy accepts the bind (exit code is not 2); the bind to
    // a documentation address itself then fails on this host (exit 1).
    let root = temp_root("http4");
    let port = free_port();
    let mut c = spawn_http(&root, port, Some("192.0.2.1"), Some("tok"));
    let st = c.wait().unwrap();
    assert_ne!(st.code(), Some(2));
}

#[test]
fn vi_output_cap() {
    let root = temp_root("vi");
    let mut csv = String::from("id,v\n");
    for i in 0..100_000 {
        csv.push_str(&format!("{i},{}\n", i % 7));
    }
    std::fs::write(root.join("big.csv"), csv).unwrap();
    let mut m = Mcp::start(&root);
    m.ok("kore_load_csv", json!({"path":"big.csv","table":"big"}));
    m.ok("kore_load_csv", json!({"path":"t.csv","table":"t"}));
    let r = m.call("kore_query", json!({"sql":"SELECT id, v FROM big"}));
    let text = r["result"]["content"][0]["text"].as_str().unwrap();
    assert!(text.len() < 1_200_000, "response not bounded: {}", text.len());
    let q: Value = serde_json::from_str(text).unwrap();
    assert_eq!(q["truncated"], true);
    assert_eq!(q["row_count"], 100_000);
    assert_eq!(q["rows"].as_array().unwrap().len(), 10_000);
    let small = m.ok("kore_query", json!({"sql":"SELECT id FROM t"}));
    assert_eq!(small["truncated"], false);
    assert_eq!(small["rows"].as_array().unwrap().len(), 200);
}

#[test]
fn vii_schemas_and_docs() {
    let root = temp_root("vii");
    let mut m = Mcp::start(&root);
    let list = m.rpc("tools/list", json!({}));
    let tools = list["result"]["tools"].as_array().unwrap();
    let readme = std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("README.md")).unwrap();
    for t in tools {
        let name = t["name"].as_str().unwrap();
        assert!(!t["description"].as_str().unwrap_or("").is_empty(), "{name} lacks description");
        let s = &t["inputSchema"];
        assert_eq!(s["type"], "object", "{name}");
        let props = s["properties"].as_object().unwrap_or_else(|| panic!("{name} has no properties"));
        for r in s["required"].as_array().unwrap() {
            assert!(props.contains_key(r.as_str().unwrap()), "{name}: required {r} not in properties");
        }
        for (k, p) in props {
            assert!(p["type"].is_string(), "{name}.{k} lacks type");
        }
        assert!(readme.contains(&format!("`{name}(")), "{name} undocumented in README");
    }
}
