#!/bin/bash
# profile.sh <image> <op> <size> <conns> [perf]   one step, with CPU, context switches, flushes, memory
cd "$(dirname "$0")" || exit; export LIB=1 NOGLOBE_IMAGE=$1
# shellcheck source-path=SCRIPTDIR
# shellcheck source=run.sh
. ./run.sh; set +e; SECS=${SECS:-6}
OUT=$PWD/tmp/prof; mkdir -p "$OUT"
start "${SYSTEM:-noglobe}"
probe() { docker run --rm --privileged --pid=host alpine sh -c 'P=$(pgrep -o -x '"${PROC:-noglobed}"'); cat /proc/$P/task/*/status 2>/dev/null | awk "/^voluntary/{v+=\$2}/^nonvol/{n+=\$2}END{printf \"%d %d \",v,n}"; awk "{printf \"%d %d \",\$14,\$15}" /proc/$P/stat; awk "\$3 ~ /^vd[a-z]\$/{w+=\$8;s+=\$10;f+=\$19;u+=\$13}END{printf \"%d %d %d %d \",w,s,f,u}" /proc/diskstats; awk "/VmHWM/{h=\$2}/VmRSS/{r=\$2}END{print h,r}" /proc/$P/status; ls /proc/$P/task | wc -l'; }
a=$(probe | tr '\n' ' ')
if [ "$5" = perf ]; then docker run -d --rm --name ng-perfrun --privileged --pid=host -v "$OUT":/out ng-perf sh -c 'P=$(pgrep -o -x '"${PROC:-noglobed}"'); sleep 1; perf record -e cpu-clock -F 499 -g --call-graph fp -p $P -o /tmp/p.data -- sleep 4 2>/dev/null >/dev/null; R=/proc/$P/root; perf report -i /tmp/p.data --symfs $R --no-children -g none --percent-limit 0.6 --stdio 2>/dev/null > /out/self.txt; perf report -i /tmp/p.data --symfs $R --children -g none --percent-limit 2 --stdio 2>/dev/null > /out/children.txt' >/dev/null; fi
docker run --rm --name bench-ramp --network bench --cpuset-cpus 4-7 --memory 5g --ulimit nofile=65536 --sysctl net.ipv4.ip_local_port_range="1024 65000" -v "$PWD/tmp:/b:ro" -e "ACCESS_KEY=$AK" -e "SECRET_KEY=$SK" debian:trixie-slim /b/s3-load --host server:9000 --system "$1" --op "$2" --size "$3" --steps "$4" --secs "$SECS" ${OBJECTS:+--objects $OBJECTS} --out /dev/null 2>&1 | tee "$OUT"/load.txt | cut -c1-200
b=$(probe | tr '\n' ' ')
R=$(awk '{for(i=1;i<=NF;i++)if($i=="req/s")s+=$(i-1)}END{print s*'"$SECS"'}' "$OUT"/load.txt)
echo "$a $b" | awk -v r="$R" -v t="$SECS" '{printf "  per request: ctx voluntary %.2f involuntary %.2f | cpu user %.3f ms sys %.3f ms | disk writes %.2f, KiB %.1f, flushes %.3f | disk busy %.0f%% | peak %.0f MiB now %.0f MiB, threads %d\n",($12-$1)/r,($13-$2)/r,($14-$3)*10/r,($15-$4)*10/r,($16-$5)/r,($17-$6)/2/r,($18-$7)/r,($19-$8)/t/10,$20/1024,$21/1024,$22}'
[ "$5" = perf ] && docker wait ng-perfrun >/dev/null 2>&1
clean
