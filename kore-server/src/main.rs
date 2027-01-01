use kore_server::config::ServerConfig;
use kore_server::KoreServer;

#[tokio::main]
async fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let cfg = match ServerConfig::from_sources(&args, |k| std::env::var(k).ok()) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("[kore-server] error: {e}");
            std::process::exit(2);
        }
    };
    let listener = match tokio::net::TcpListener::bind(cfg.addr).await {
        Ok(l) => l,
        Err(e) => {
            eprintln!("[kore-server] error: cannot bind {}: {e}", cfg.addr);
            std::process::exit(1);
        }
    };
    let addr = listener.local_addr().expect("local address");
    eprintln!("[kore-server] PostgreSQL wire protocol on {addr}");
    let server = KoreServer::new(&addr.to_string()).with_auth(cfg.auth);
    if let Err(e) = server.serve(listener).await {
        eprintln!("[kore-server] error: {e}");
        std::process::exit(1);
    }
}
