use kore_api::config::Config;

#[tokio::main]
async fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let cfg = match Config::from_sources(&args, |k| std::env::var(k).ok()) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("[kore-api] error: {e}");
            std::process::exit(2);
        }
    };
    let listener = match tokio::net::TcpListener::bind(cfg.addr).await {
        Ok(l) => l,
        Err(e) => {
            eprintln!("[kore-api] error: cannot bind {}: {e}", cfg.addr);
            std::process::exit(1);
        }
    };
    let addr = listener.local_addr().expect("local address");
    println!("[kore-api] listening on http://{addr}");
    if cfg.auth_disabled() {
        println!("[kore-api] WARNING: authentication is disabled (loopback only)");
    } else if !addr.ip().is_loopback() {
        println!("[kore-api] WARNING: no TLS; credentials cross the network in clear text");
    }
    if let Err(e) = axum::serve(listener, kore_api::app(&cfg)).await {
        eprintln!("[kore-api] error: {e}");
        std::process::exit(1);
    }
}
