#!/bin/sh
# Week 3 live run start script (docs/live_design.md, "Auto-resume"): the live checker, then a feeder that adds the
# next staged file by the clock. Safe to start twice: with `live_auto_resume = on` the second live checker is
# refused by the run lock, and then this script starts no feeder.
#
# usage: live_run.sh <kore home> <log dir> <staging dir> <watched folder> <binary> [interval_secs=7200] [step_secs=30]
#
# Feeder: the next file is due <interval> seconds after the last "added ... epoch=" line of feeder.log (wall clock),
# so after a sleep or a reboot an overdue file is added at once, and only one, then the wait starts again.
# Stop: create <kore home>/demo/KILL. Limit: a reboot resumes only after the owner logs on (Task Scheduler at logon).
H=$1; D=$2; S=$3; F=$4; B=$5; I=${6:-7200}; T=${7:-30}
K=$H/demo/KILL
export KORE_SELF_HOME=$H
mkdir -p "$D"
if [ -e "$K" ]; then echo "$(date '+%m-%d %H:%M') KILL present, not started" >> "$D/run.log"; exit 0; fi
M="$D/live.exit.$(date +%s)"
echo "$(date '+%m-%d %H:%M') live start" >> "$D/run.log"
( "$B" demo live "$F" >> "$D/run.out" 2>> "$D/run.err"; echo $? > "$M" ) &
sleep 10
if [ -e "$M" ]; then
  echo "$(date '+%m-%d %H:%M') live exit=$(cat "$M") at start (refused, e.g. already running): no feeder" >> "$D/run.log"
  exit 0
fi
(
  while true; do
    sleep "$T"
    [ -e "$M" ] && { echo "$(date '+%m-%d %H:%M') live ended, feeder stops"; break; }
    [ -e "$K" ] && { echo "$(date '+%m-%d %H:%M') KILL present, feeder stops"; break; }
    next=""
    for f in $(ls "$S"); do [ -e "$F/$f" ] || { next=$f; break; }; done
    [ -z "$next" ] && { echo "$(date '+%m-%d %H:%M') feeder done"; break; }
    last=$(grep -o 'epoch=[0-9]*' "$D/feeder.log" 2>/dev/null | tail -1 | cut -d= -f2)
    now=$(date +%s)
    if [ -z "$last" ] || [ $((now - last)) -ge "$I" ]; then
      cp "$S/$next" "$F/.$next.tmp" && mv "$F/.$next.tmp" "$F/$next" && echo "$(date '+%m-%d %H:%M') added $next epoch=$now"
    fi
  done
) >> "$D/feeder.log" 2>&1 &
while [ ! -e "$M" ]; do sleep 5; done
echo "$(date '+%m-%d %H:%M') live exit=$(cat "$M")" >> "$D/run.log"
wait
