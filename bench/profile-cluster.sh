#!/bin/bash
# profile-cluster.sh <op> <size> <connections>
# Where four nodes of noglobe spend their processor time under one load.
# Writes tmp/prof/cluster-self.txt and cluster-children.txt; needs the image
# ng-perf (perf in Debian). DELAY: seconds before it starts; reads begin after
# their objects are uploaded. See profile.sh for a single node.
cd "$(dirname "$0")" || exit
set -- "$1" "$2" "$3"; ARGS=("$@"); set --
# shellcheck source-path=SCRIPTDIR
# shellcheck source=cluster.sh
. ./cluster.sh
start_cluster noglobe || exit 1
mkdir -p tmp/prof
docker run -d --rm --name ng-perfrun --privileged --pid=host -v "$PWD/tmp/prof:/out" -e "DELAY=${DELAY:-2}" ng-perf sh -c 'sleep $DELAY
  P=$(pgrep -d, -x noglobed); F=${P%%,*}
  perf record -e cpu-clock -F 299 -g --call-graph fp -p $P -o /tmp/p.data -- sleep 4 > /dev/null 2>&1
  perf report -i /tmp/p.data --symfs /proc/$F/root --no-children -g none --percent-limit 0.5 --stdio 2> /dev/null > /out/cluster-self.txt
  perf report -i /tmp/p.data --symfs /proc/$F/root --children -g none --percent-limit 1.5 --stdio 2> /dev/null > /out/cluster-children.txt' > /dev/null
OUT=profile measure noglobe "${ARGS[0]}" "${ARGS[1]}" "${ARGS[2]}" 7 | cut -c1-190
rm -f results/profile.jsonl
docker stats --no-stream --format '{{.Name}} cpu {{.CPUPerc}} memory {{.MemUsage}}' bench-n1 bench-n2 bench-n3 bench-n4
docker wait ng-perfrun > /dev/null 2>&1
grep -v '^#' tmp/prof/cluster-self.txt | grep . | cut -c1-150 | head -40
