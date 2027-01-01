#[test]
fn worker_bind_default_is_loopback() {
    std::env::remove_var("KORE_WORKER_BIND");
    assert_eq!(kore_net::worker_bind_addr(), "127.0.0.1:0");
}
