# Exit tests: Clippy in kore-core and kore-store

Registered before the code changes; not to be changed afterwards. Base: fd70a3c5.

1. `cargo clippy --release --locked -p kore-core -p kore-store -- -D warnings` exits 0.
2. Every kore-core and kore-store finding of the Rust 1.101.0 CI run is fixed or has a reasoned allow.
3. `cargo test --release -p kore-core -p kore-store` has no failure.
4. Written bytes: `writer_pins.txt`, `v4_writer_bytes.txt`, `v5_writer_bytes.txt` and the fixtures are
   unchanged and their tests pass.

Baseline on fd70a3c5: old_files 2, conformance 1, codecs 14, nulls 2, v4_writer 3 passed, 0 failed.
