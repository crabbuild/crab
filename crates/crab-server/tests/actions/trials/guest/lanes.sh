#!/bin/bash
# Runs every case but `long`, `disk` and `versions` in two lanes, then the counted and
# timed runs alone. Usage: lanes.sh <name> <commit>. Follow ~/lanes-<name>.log.
NAME=$1; SOURCE=$2; BINARY=~/server-$NAME
. ~/s3.env
mkdir -p ~/trials
rm -f ~/lanes-$NAME.done
: > ~/lanes-$NAME.log
own=$(docker image inspect crab-own-tools --format '{{.Id}}')
root=$(docker image inspect crab-own-root --format '{{.Id}}')
lane() { # label port cases…
  local label=$NAME-$1 port=$2; shift 2
  bash ~/e2e-dir/run.sh $label $BINARY $SOURCE --port $port "$@"
  echo "$(date +%T) $label $(tail -1 ~/results/$label/log)" >> ~/lanes-$NAME.log
}
(
  lane operator 18081 operator
  lane a 18081 steps crash language lasting several
  lane c 18081 locals caches history repositories shared scripts
) &
sleep 5
(
  lane b 18082 logs context rotate gate transfers restart boundaries inputs concurrency
  lane d 18082 network pins wide
  lane e 18082 --image "$own" --root-image "$root" tools
) &
wait
echo "containers left: $(docker ps -aq | wc -l)" >> ~/lanes-$NAME.log
part() { # label script arguments…
  local label=$NAME-$1 script=$2; shift 2
  mkdir -p ~/results/$label
  TMPDIR=~/trials python3 ~/e2e-dir/$script --binary $BINARY --media ~/media --receipt ~/receipt.json --source $SOURCE --bucket $QA_BUCKET "$@" > ~/results/$label/log 2>&1
  echo "exit $?" >> ~/results/$label/log
  echo "$(date +%T) $label $(tail -1 ~/results/$label/log)" >> ~/lanes-$NAME.log
}
part flow flow.py --project project --count
part many flow.py --project many --count --stop-after push
part large flow.py --project large --count --stop-after push
part latency latency.py --pushes 15 --pause 2.0
part latency-30 latency.py --pushes 15 --pause 2.0 --delay 30
touch ~/lanes-$NAME.done
