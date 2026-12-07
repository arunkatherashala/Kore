#!/bin/sh
# K1a template of a day run (copy it per day and fill the 6 values). Every log row goes to a KORE table through
# `kore-self --kore-note`; there is no run.out (the run summary is the final row of <home>/<owner>/live/health.kore and
# the "live run stop" event of the log). Stop: create the KILL file of the owner.
# usage: live_day_run.sh <binary> <home> <owner> <folder> <staging> <runlog.kore> [secs between files, default 7200]
B=$1; H=$2; O=$3; F=$4; S=$5; L=$6; GAP=${7:-7200}
K=$H/$O/KILL
note() { "$B" --kore-note "$L" "$@"; }
export KORE_SELF_HOME=$H
(
  for f in $(ls "$S"); do
    [ -e "$F/$f" ] && continue
    [ -e "$K" ] && { note who=feeder event=kill; break; }
    cp "$S/$f" "$F/.$f.tmp" && mv "$F/.$f.tmp" "$F/$f" && note who=feeder event=added file="$f"
    i=0; while [ $i -lt $((GAP / 10)) ] && [ ! -e "$K" ]; do sleep 10; i=$((i+1)); done
  done
  note who=feeder event=done
) &
note who=live event=start
"$B" "$O" live "$F" > /dev/null 2> "$L.err.tmp"; code=$?
note who=live event=exit code=$code err="$(head -c 3000 "$L.err.tmp")"
rm -f "$L.err.tmp"
wait
