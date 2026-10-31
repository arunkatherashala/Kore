#!/bin/sh
# Old-vs-new kore-store comparison driver (Git Bash). Usage: run_ff_vs_old.sh OUTDIR "10000 100000" REPS [DATADIR]
# DATADIR must hold data_N.jsonl / rdata_N.jsonl (generators in this dir). Old/new runs are interleaved
# back to back, alternating which goes first. CPU load (typeperf, 3 samples) is logged before/after each run.
OUT=${1:?outdir}; SIZES=${2:-"10000 100000"}; REPS=${3:-5}; DATA=${4:-$OUT}
OLD=${OLD_EXE:-C:/Users/skathera/kw/target-scratchold/release/examples/bench_log_formats.exe}
NEW=${NEW_EXE:-C:/Users/skathera/kw/target-scratchff/release/examples/bench_log_formats.exe}
mkdir -p "$OUT"; cd "$OUT"
load() { typeperf "\\Processor(_Total)\\% Processor Time" -sc 3 2>/dev/null | sed -n 2,4p | tr -d '"' | awk -F, '{s+=$2;n++} END{printf "%.0f", s/n}'; }
for ds in data rdata; do for n in $SIZES; do
  TT=40; [ "$n" -le 10000 ] && TT=100
  for r in $(seq 1 $REPS); do
    if [ $((r % 2)) -eq 1 ]; then ORDER="old new"; else ORDER="new old"; fi
    for v in $ORDER; do
      if [ $v = old ]; then EXE=$OLD; else EXE=$NEW; fi
      b=$(load)
      timeout 900 "$EXE" --data $DATA/${ds}_$n.jsonl --n $n --work "$OUT/w_${v}_${ds}_$n" --out res_${v}_${ds}_${n}_r$r.json --build-reps 2 --reps 5 --tamper-trials $TT 2> log_${v}_${ds}_${n}_r$r.txt
      rc=$?
      a=$(load)
      echo "ds=$ds n=$n rep=$r build=$v rc=$rc cpu_before=$b% cpu_after=$a% $(date +%H:%M:%S)" | tee -a load.txt
    done
  done
done; done
echo DONE >> load.txt
