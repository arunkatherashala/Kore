fn main() {
    let port = std::env::args()
        .skip_while(|a| a != "--port")
        .nth(1)
        .and_then(|p| p.parse::<u16>().ok())
        .unwrap_or(9001);

    // Tasks are not authenticated: any other interface must be asked for.
    let host = std::env::args()
        .skip_while(|a| a != "--bind")
        .nth(1)
        .unwrap_or_else(|| "127.0.0.1".to_string());
    let addr = format!("{host}:{port}");
    eprintln!("[kore-worker-node] Starting on {addr}");
    eprintln!("[kore-worker-node] Ready to receive distributed query tasks");
    
    kore_dist_net::run_worker(&addr).expect("Worker failed");
}
