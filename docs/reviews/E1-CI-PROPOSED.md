# E1 CI — proposed ci.yml (blocked: workflows permission)

2026-12-24: applying this directly failed with
`403 Resource not accessible by integration` on both push_files and
create_or_update_file for `.github/workflows/ci.yml` — the GitHub App
installation lacks the **Workflows** permission. Two ways to land E1:

1. Owner grants Workflows permission to the Muse GitHub App
   (repo Settings → Integrations / GitHub Apps), then this file is
   applied to `.github/workflows/ci.yml` unchanged; or
2. Owner/system assistant copies the YAML below over
   `.github/workflows/ci.yml` and pushes.

Changes vs current ci.yml: triggers on master-kore-engine + fileformat;
test step unmasked (grep/||true removed), kore-store/kore-coord/kore-ffi
added; kore-tpch constant-grep step removed; fmt + clippy (-D warnings)
blocking. If unmasked CI is red from pre-existing failures, analyse —
do not re-mask.

```yaml
name: KORE CI

on:
  push:
    branches: [master, main, master-kore-engine, fileformat]
  pull_request:
    branches: [master, main, master-kore-engine, fileformat]

env:
  CARGO_TERM_COLOR: always
  RUST_BACKTRACE: 1

jobs:
  # ── 1. Build + Test all crates ──────────────────────────────────────────────
  test:
    name: Build & Test (Ubuntu)
    runs-on: ubuntu-latest
    steps:
      - uses: actions/checkout@v4

      - name: Install Rust stable
        uses: dtolnay/rust-toolchain@stable
        with:
          components: rustfmt, clippy

      - name: Cache Cargo registry
        uses: actions/cache@v4
        with:
          path: |
            ~/.cargo/registry
            ~/.cargo/git
            target
          key: ${{ runner.os }}-cargo-${{ hashFiles('**/Cargo.lock') }}
          restore-keys: ${{ runner.os }}-cargo-

      - name: Build workspace (release)
        run: cargo build --release --workspace 2>&1 | tail -5

      - name: Run all tests
        run: |
          cargo test --release \
            -p kore-core \
            -p kore-sql \
            -p kore-join \
            -p kore-window \
            -p kore-vectorized \
            -p kore-jit \
            -p kore-sortmerge \
            -p kore-mlx \
            -p kore-kafka \
            -p kore-node \
            -p kore-dist-net \
            -p kore-compress \
            -p kore-bloom \
            -p kore-store \
            -p kore-coord \
            -p kore-ffi


  # ── 2. Python bindings test ────────────────────────────────────────────────
  python:
    name: Python Bindings (Ubuntu)
    runs-on: ubuntu-latest
    needs: test
    steps:
      - uses: actions/checkout@v4

      - name: Install Rust stable
        uses: dtolnay/rust-toolchain@stable

      - name: Cache Cargo
        uses: actions/cache@v4
        with:
          path: |
            ~/.cargo/registry
            ~/.cargo/git
            target
          key: ${{ runner.os }}-cargo-python-${{ hashFiles('**/Cargo.lock') }}

      - name: Build Python DLL
        run: cargo build --release -p kore-python

      - name: Set up Python 3.12
        uses: actions/setup-python@v5
        with:
          python-version: "3.12"

      - name: Generate test CSV
        run: |
          python3 -c "
          import csv, random
          random.seed(42)
          with open('test_data.csv', 'w', newline='') as f:
              w = csv.writer(f)
              w.writerow(['id','category','amount','score'])
              for i in range(1000):
                  w.writerow([i+1, ['A','B','C'][i%3], round(random.uniform(10,500),2), random.randint(1,100)])
          print('Generated 1000 rows')
          "

      - name: Test Python bindings
        run: |
          python3 - <<'EOF'
          import sys, os, ctypes, json
          sys.path.insert(0, 'kore-python')
          from kore import KoreSession

          sess = KoreSession()
          sess.load_csv("data", "test_data.csv")
          n = sess.row_count("data")
          assert n == 1000, f"Expected 1000 rows, got {n}"

          rows = sess.query("SELECT category, COUNT(*) as cnt FROM data GROUP BY category ORDER BY category")
          assert len(rows) == 3, f"Expected 3 groups, got {len(rows)}"
          print(f"✅ Python bindings work: {n} rows, {len(rows)} groups")
          for r in rows:
              print(f"   {r}")

          rows2 = sess.query("SELECT * FROM data WHERE amount > 400 ORDER BY amount DESC LIMIT 3")
          print(f"✅ Filter+Sort: {rows2}")
          print("✅ All Python binding tests passed!")
          EOF

  # ── 3. Lint ────────────────────────────────────────────────────────────────
  lint:
    name: Clippy + Format
    runs-on: ubuntu-latest
    steps:
      - uses: actions/checkout@v4

      - name: Install Rust stable
        uses: dtolnay/rust-toolchain@stable
        with:
          components: rustfmt, clippy

      - name: Cache Cargo
        uses: actions/cache@v4
        with:
          path: |
            ~/.cargo/registry
            ~/.cargo/git
            target
          key: ${{ runner.os }}-cargo-lint-${{ hashFiles('**/Cargo.lock') }}

      - name: Format check
        run: cargo fmt --all -- --check

      - name: Clippy
        run: |
          cargo clippy --release --workspace -- -D warnings
```
