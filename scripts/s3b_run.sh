#!/bin/sh
# S3 test: usage s3_run.sh <name> <learn_from_wrong on|off>; scratch only: a copy of day2-start, the 12 day2 files one
# by one (1 poll each); after file 1 the 5 saved owner labels are given with live-feedback; report + replay.
W=/c/Users/skathera/AppData/Local/Temp/claude/7f7596edcdf0d251/75ecfc96-88bb-4174-9290-83105f566c76/scratchpad/s3
ST=/c/Users/skathera/kw/live-day2/staging; LB=/c/Users/skathera/kw/live-labels/thr_if_labels_2026-11-16.txt
B=/c/Users/skathera/kw/live-bin/kore-self-s3b.exe
N=$1; H=$W/h-$N; F=$W/f-$N
[ -e $H ] && { echo "$H exists"; exit 1; }
mkdir -p $F; cp -r /c/Users/skathera/kw/live-demo-home/day2-start $H
{
  echo "live_watch = on"
  echo "live_folder = $(cygpath -m $F)"
  echo "live_poll_secs = 5"
  echo "live_max_polls = 1"
  echo "live_questions_per_day = 10"
  echo "live_robust_evidence = on"
  echo "live_idea_sets = on"
  echo "live_learn_from_wrong = $2"
} > $H/demo/controller.txt
export KORE_SELF_HOME=$(cygpath -m $H)
k=0
for f in $(ls $ST); do
  cp $ST/$f $F/; $B demo live $(cygpath -m $F) > /dev/null 2>> $W/$N.err || echo "run failed after $f" >> $W/$N.err
  k=$((k+1))
  if [ $k -eq 1 ]; then
    grep -v '^#' $LB | while IFS='|' read id file sha row a b c label note; do
      $B demo live-feedback "$id" "$label" "$note" >> $W/$N.fb 2>&1
    done
  fi
done
$B demo live-report > $W/$N.report.txt 2>&1
$B demo live-replay > $W/$N.replay.txt 2>&1
echo "$N done $(cut -c1-150 $W/$N.replay.txt)"
