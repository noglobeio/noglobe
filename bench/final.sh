#!/bin/bash
# Every measurement of docs/wiki/Performance.md, one after the other (about
# half an hour). PYTHON needs boto3.
cd "$(dirname "$0")" || exit
"${PYTHON:?set it to a python3 with boto3}" -c "import boto3" || exit 1
# Other systems for a comparison of your own: ALL="noglobe minio" ./final.sh
read -ra ALL <<< "${ALL:-noglobe}"
# One phase for every system before the next phase: what changes on the machine
# over time then hits all of them alike.
for p in get-4k put-4k get-64k put-64k get-many get-16m put-16m get-256m put-256m; do
  pmset -g batt 2> /dev/null | head -1
  PHASES=$p ./ramp.sh "${ALL[@]}"
done
./cluster.sh "${ALL[@]}"
./run.sh "${ALL[@]}"
TOOL=ab ./run.sh "${ALL[@]}"
./usage.sh
node report.mjs
