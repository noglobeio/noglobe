#!/bin/bash
# try-image.sh IMAGE VERSION: set up a server with the image, start it, ask it.
set -euo pipefail
image=$1 version=$2; id=try-$$
trap 'docker rm -f $id > /dev/null 2>&1; docker volume rm $id-config $id-data > /dev/null 2>&1' EXIT
[ "$(docker run --rm "$image" --version)" = "noglobed $version" ]
docker run --rm -v $id-config:/etc/noglobe -v $id-data:/data --entrypoint noglobe "$image" \
  setup --disk /data/disk1 --listen 0.0.0.0:9000 --without-tls > /dev/null
docker run -d --name $id --init -p 127.0.0.1::9000 -v $id-config:/etc/noglobe:ro -v $id-data:/data "$image" > /dev/null
at=http://$(docker port $id 9000/tcp | head -n 1)
for _ in $(seq 30); do curl -fsS -o /dev/null "$at/_noglobe/health/ready" 2> /dev/null && break; sleep 1; done
curl -fsS -o /dev/null "$at/_noglobe/health/ready"
grep -q '<title>' <<< "$(curl -fsS "$at/_noglobe/console/")"
echo "$image: starts, ready, console"
