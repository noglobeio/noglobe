#!/bin/bash
# One-time setup of the evaluation cluster. Refuses to touch existing data:
# `noglobe disk format` only accepts empty directories.
set -euo pipefail
cd /etc/noglobe
if [ -e node-1.toml ]; then
  echo "Already set up. To start over: docker compose down --volumes (deletes all data)." >&2
  exit 1
fi
noglobe cluster certs . --nodes 1,2,3

cluster=""
for n in 1 2 3; do
  mkdir "/data/$n/disk"
  if [ -z "$cluster" ]; then
    cluster=$(noglobe disk format "/data/$n/disk" --confirm "/data/$n/disk" | awk '$1 == "cluster_id:" { print $2 }')
  else
    noglobe disk format "/data/$n/disk" --confirm "/data/$n/disk" --cluster-id "$cluster" > /dev/null
  fi
done

config() { # node, disk path
  cat <<EOF
mode = "distributed"

[s3]
listen = "0.0.0.0:9000"
region = "us-east-1"

[[disk]]
path = "$2"

[security]
master_key_file = "/etc/noglobe/master.key"

[auth]
# compose.yaml publishes the ports on localhost only. On a network, use
# tls_cert_file and tls_key_file in [s3] instead.
console_without_tls = true

[cluster]
node = $1
listen = "0.0.0.0:9100"
ca_file = "/etc/noglobe/ca.crt"
cert_file = "/etc/noglobe/node-$1.crt"
key_file = "/etc/noglobe/node-$1.key"
EOF
  for p in 1 2 3; do
    printf '\n[[cluster.peer]]\nid = %s\naddress = "node%s:9100"\n' "$p" "$p"
  done
}

# The first node is bootstrapped while it is stopped; the others join it.
config 1 /data/1/disk > /tmp/bootstrap.toml
if [ -n "$ROOT_PASSWORD" ]; then
  noglobe admin bootstrap --config /tmp/bootstrap.toml --password-stdin <<< "$ROOT_PASSWORD"
else
  noglobe admin bootstrap --config /tmp/bootstrap.toml --generate-password
fi
for n in 1 2 3; do config "$n" /data/disk > "node-$n.toml"; done
chown -R 10001:10001 /etc/noglobe /data/1 /data/2 /data/3
echo "Done. Start the cluster with: docker compose up -d"
