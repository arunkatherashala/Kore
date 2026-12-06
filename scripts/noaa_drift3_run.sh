#!/bin/sh
# D3: usage noaa_drift3_run.sh <data dir> <name> <drift_rate on|off>; fresh home, the files one by one (1 poll each)
D=$1; N=$2; B=/c/Users/skathera/kw/live-bin/kore-self-drift-d3.exe
H=$D/home-$N; F=$D/folder-$N; O=$D/out-$N
[ -e $H ] && { echo "$H exists"; exit 1; }
mkdir -p $H/demo $F $O; printf '[L2]\nlive_watch\n' > $H/demo/autonomy_policy.txt
printf 'live_watch = on\nlive_folder = %s\nlive_poll_secs = 5\nlive_max_polls = 1\nlive_questions_per_day = 10\nlive_robust_evidence = on\nlive_idea_search = on\nlive_idea_sets = on\nlive_idea_backcheck = on\nlive_drift = on\nlive_drift_rate = %s\n' "$(cygpath -m $F)" "$3" > $H/demo/controller.txt
export KORE_SELF_HOME=$(cygpath -m $H)
for f in $(ls $D/files); do cp $D/files/$f $F/; $B demo live $(cygpath -m $F) > /dev/null 2>> $O/run.err || echo "run failed after $f" >> $O/run.err; done
$B demo live-report > $O/report.txt 2>&1; $B demo live-replay > $O/replay.txt 2>&1
python -I -c "
import re,sys
acc={}
for l in open(sys.argv[1]):
  m=re.match(r'  (accept|replace|retire) (\S+) (\S+): train',l)
  if not m: continue
  a,f,c=m.groups()
  if a=='retire': acc.pop(f,None)
  else: acc[f]=c
for f,c in sorted(acc.items()): print(c)
" $(cygpath -m $O/report.txt) > $O/accepted.codes
echo "$N done $(cut -c1-120 $O/replay.txt)"
