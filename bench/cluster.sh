#!/bin/bash
# Compare clusters of four nodes under identical limits, one at a time.
#
#   ./cluster.sh noglobe rustfs minio garage
#
# Every node gets one CPU, 1 GiB of memory and a fresh volume; connections are
# spread evenly over the nodes. At the end one node is killed under load.
# How each system protects the data (its default for four nodes):
#   noglobe  3 full copies, confirmed by 2 nodes, flushed to disk
#   garage   3 full copies, confirmed by 2 nodes, not flushed by default
#   minio    erasure coding, 2 data + 2 parity
#   rustfs   erasure coding, 2 data + 2 parity
# Results: results/cluster.jsonl
# SIZES=none measures only 16 MiB objects, SIZES="4096" those and 4 KiB.
cd "$(dirname "$0")" || exit
export LIB=1
# shellcheck source-path=SCRIPTDIR
# shellcheck source=run.sh
# shellcheck source-path=SCRIPTDIR
# shellcheck source=run.sh
. ./run.sh
trap clean_all EXIT
NODES=n1:9000,n2:9000,n3:9000,n4:9000

clean_all() {
  for i in 1 2 3 4; do
    docker rm -f "bench-n$i" > /dev/null 2>&1
    docker volume rm "bench-n$i" > /dev/null 2>&1
  done
  docker volume rm bench-etc > /dev/null 2>&1
  true
}
member() { # number, image, arguments; extra docker options in OPTS
  local i=$1; shift
  docker run -d --name "bench-n$i" --hostname "n$i" --network bench --network-alias "n$i" \
    --cpuset-cpus $((i - 1)) --memory 1g --memory-swap 1g --ulimit nofile=65536 -v "bench-n$i:/data" "${OPTS[@]}" "$@" > /dev/null
}

start_cluster() {
  clean_all
  for i in 1 2 3 4; do
    docker volume create "bench-n$i" > /dev/null
    docker run --rm -v "bench-n$i:/data" alpine chmod 777 /data
  done
  AK=$ACCESS_KEY SK=$SECRET_KEY
  case ${1%%-*} in
    noglobe)
      docker volume create bench-etc > /dev/null
      OPTS=(-v bench-etc:/etc/noglobe)
      for i in 1 2 3 4; do OPTS+=(-v "bench-n$i:/data/$i"); done
      docker run --rm --user 0 --entrypoint bash "${OPTS[@]}" -v "$PWD/../deploy/compose/setup.sh:/setup.sh:ro" \
        -e NODES="1 2 3 4" -e HOST_PREFIX=n -e ROOT_PASSWORD=benchmark-passphrase-42 noglobe:dev /setup.sh > tmp/cluster-setup.log 2>&1 || { cat tmp/cluster-setup.log; return 1; }
      for i in 1 2 3 4; do
        OPTS=(-v bench-etc:/etc/noglobe:ro)
        [ $i = 1 ] && OPTS+=(-p 127.0.0.1:9500:9000)
        member $i "${NOGLOBE_IMAGE:-noglobe:dev}" --config "/etc/noglobe/node-$i.toml"
      done ;;
    rustfs)
      OPTS=(-e "RUSTFS_ACCESS_KEY=$ACCESS_KEY" -e "RUSTFS_SECRET_KEY=$SECRET_KEY" -e "RUSTFS_VOLUMES=http://n{1...4}:9000/data")
      for i in 1 2 3 4; do member $i rustfs/rustfs:latest; done ;;
    minio)
      OPTS=(-e "MINIO_ROOT_USER=$ACCESS_KEY" -e "MINIO_ROOT_PASSWORD=$SECRET_KEY")
      for i in 1 2 3 4; do member $i cgr.dev/chainguard/minio:latest server 'http://n{1...4}:9000/data'; done ;;
    garage)
      local secret id; secret=$(openssl rand -hex 32)
      for i in 1 2 3 4; do
        cat > "tmp/garage-$i.toml" <<T
metadata_dir = "/data/meta"
data_dir = "/data/data"
db_engine = "lmdb"
replication_factor = 3
rpc_bind_addr = "[::]:3901"
rpc_public_addr = "n$i:3901"
rpc_secret = "$secret"
[s3_api]
s3_region = "us-east-1"
api_bind_addr = "[::]:9000"
T
        OPTS=(-v "$PWD/tmp/garage-$i.toml:/etc/garage.toml:ro")
        member $i dxflrs/garage:v2.3.0
      done
      sleep 2
      g() { docker exec "bench-n${N:-1}" /garage "$@" 2> /dev/null; }
      for i in 1 2 3 4; do
        id=$(N=$i g node id | head -1)
        g node connect "$id" > /dev/null
        g layout assign -z "z$i" -c 20G "${id%@*}" > /dev/null
      done
      g layout apply --version 1 > /dev/null
      g key import --yes "$ACCESS_KEY" "$SECRET_KEY" -n bench > /dev/null
      g key allow --create-bucket "$ACCESS_KEY" > /dev/null ;;
  esac
  for i in 1 2 3 4; do
    for _ in $(seq 60); do
      [ "$(docker inspect -f '{{.State.Running}}' "bench-n$i")" = true ] || { docker logs "bench-n$i" 2>&1 | tail -3; return 1; }
      docker run --rm --network bench alpine sh -c "wget -T 2 -O /dev/null http://n$i:9000/ 2>&1; true" | grep -E 'HTTP/1.1 [234]' > /dev/null && break
      sleep 0.5
    done
  done
  sleep 3
  if [[ $1 == noglobe* ]]; then read -r AK SK < <(node make-key.mjs http://localhost:9500 benchmark-passphrase-42); fi
}

measure() { # system, op, size, connections, seconds
  docker run --rm --name bench-ramp --network bench --network-alias ramp --cpuset-cpus "$LOAD_CPUS" --memory 4g --ulimit nofile=65536 \
    -v "$PWD/results:/results" -v "$PWD/tmp:/b:ro" -e "ACCESS_KEY=$AK" -e "SECRET_KEY=$SK" debian:trixie-slim \
    /b/s3-load --host n1:9000 --nodes $NODES --system "$1" --op "$2" --size "$3" --steps "$4" --secs "$5" --out "/results/${OUT:-cluster}.jsonl" 2>&1
}

for system in "$@"; do
  start_cluster "$system" || { echo "$system did not start"; continue; }
  [ "$SIZES" = none ] || for size in ${SIZES-4096 65536 1048576}; do
    measure "$system" put "$size" 32,256 5
    measure "$system" get "$size" 32,256 5
  done
  measure "$system" put 16777216 16 5
  measure "$system" get 16777216 16 5
  [ -n "$SIZES" ] && continue # a quick look without the lost node
  for i in 1 2 3 4; do
    docker inspect -f "$system n$i: running={{.State.Running}} out_of_memory={{.State.OOMKilled}}" "bench-n$i"
    docker stats --no-stream --format "$system n$i: memory {{.MemUsage}}" "bench-n$i"
  done | tee -a results/cluster-state.txt
  # One node dies three seconds into the measurement.
  (sleep 5; docker kill bench-n3 > /dev/null) &
  OUT=cluster-kill measure "$system" mixed 65536 64 12
  wait
done
