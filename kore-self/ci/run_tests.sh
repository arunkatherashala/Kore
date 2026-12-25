#!/usr/bin/env bash
# CI test runner for kore-self.
#   run_tests.sh parallel : every test except the names in serial_tests.txt
#   run_tests.sh serial   : the names in serial_tests.txt, one at a time (--test-threads=1), one printed retry
set -u
here="$(cd "$(dirname "$0")" && pwd)"
list="${SERIAL_LIST:-$here/serial_tests.txt}"
mapfile -t serial < <(grep -v '^[[:space:]]*\(#\|$\)' "$list" | tr -d '\r')
mode="${1:-parallel}"
if [ "$mode" = parallel ]; then
  skips=()
  for t in "${serial[@]}"; do skips+=(--skip "$t"); done
  exec cargo test ${CARGO_FLAGS:-} -p kore-self --bin kore-self -- "${skips[@]}"
fi
fail=0
for t in "${serial[@]}"; do
  if cargo test ${CARGO_FLAGS:-} -p kore-self --bin kore-self -- --exact "$t" --test-threads=1; then
    echo "serial ok: $t"
    continue
  fi
  echo "RETRY: $t failed on the first attempt; retrying once"
  echo "::warning::RETRY happened for $t (first attempt failed)"
  if cargo test ${CARGO_FLAGS:-} -p kore-self --bin kore-self -- --exact "$t" --test-threads=1; then
    echo "RETRY PASSED: $t passed on the second attempt (first attempt failed: flaky)"
  else
    echo "RETRY FAILED: $t failed twice"
    fail=1
  fi
done
exit $fail
