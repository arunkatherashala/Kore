#!/bin/sh
# Paired, interleaved driver for docs/latest_store_vs_old.md.
#   run_latest_store_vs_old.sh OUTDIR "10000 100000" ROUNDS [PREFIX] [BUILD_REPS] [REPS]
# Variants per round, back to back on the same machine state:
#   o1 = OLD kore-store (main-Digital-Life-AI d8997ba8), log format 1
#   o3 = OLD kore-store, log format 3 (journal MANIFEST)
#   l1 = LATEST kore-store/kore-core (origin/fileformat, path-limited checkout), log format 1
#   l3 = LATEST kore-store/kore-core, log format 3
# KORE_OLD_EXE / KORE_LATEST_EXE / KORE_DATA_DIR / KORE_WORK_DIR override the defaults below.
set -e
OUT=${1:?outdir}; SIZES=${2:-"10000"}; ROUNDS=${3:-3}; PREFIX=${4:-rdata}; BR=${5:-2}; REPS=${6:-5}
HERE=$(cd "$(dirname "$0")" && pwd)
OLD=${KORE_OLD_EXE:-C:/Users/skathera/kw/target-dlold/release/examples/bench_log_formats.exe}
LAT=${KORE_LATEST_EXE:-C:/Users/skathera/kw/target-dllatest/release/examples/bench_log_formats.exe}
DATA=${KORE_DATA_DIR:-C:/Users/skathera/AppData/Local/Temp/kfb}
WORK=${KORE_WORK_DIR:-C:/Users/skathera/AppData/Local/Temp/dlls_w}
mkdir -p "$OUT" "$WORK"
load() { typeperf "\\Processor(_Total)\\% Processor Time" -sc 3 2>/dev/null | grep -E '^"[0-9]' | tr '\n' ' ' >> "$OUT/load.txt"; echo >> "$OUT/load.txt"; }
for n in $SIZES; do
  F="$DATA/${PREFIX}_$n.jsonl"
  [ -f "$F" ] || python -I "$HERE/format_bench_gen_realistic.py" "$F" $n
  TT=40; [ "$n" -gt 100000 ] && TT=0
  r=1
  while [ $r -le $ROUNDS ]; do
    for v in o1 o3 l1 l3; do
      case $v in o1) EXE=$OLD; FMT=1;; o3) EXE=$OLD; FMT=3;; l1) EXE=$LAT; FMT=1;; l3) EXE=$LAT; FMT=3;; esac
      echo "load before $PREFIX $n r$r $v: $(date -u +%H:%M:%S)" >> "$OUT/load.txt"; load
      rc=0
      "$EXE" --data "$F" --n $n --work "$WORK/w_${PREFIX}_${n}_$v" --out "$OUT/${PREFIX}_${n}_${v}_r$r.json" --build-reps $BR --reps $REPS --format $FMT --sql-lookups 5 --tamper-trials $TT > "$OUT/log_${PREFIX}_${n}_${v}_r$r.txt" 2>&1 || rc=$?
      echo "exit $PREFIX $n r$r $v: $rc" >> "$OUT/exit.txt"
      echo "load after $PREFIX $n r$r $v: $(date -u +%H:%M:%S)" >> "$OUT/load.txt"; load
      rm -rf "$WORK/w_${PREFIX}_${n}_$v"
    done
    r=$((r+1))
  done
done
echo DONE > "$OUT/DONE"
