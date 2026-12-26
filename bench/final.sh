#!/bin/bash
# Every measurement of docs/wiki/Performance.md, one after the other (over an
# hour). PYTHON needs boto3.
cd "$(dirname "$0")"
ALL="noglobe rustfs minio garage garage-fsync seaweedfs seaweedfs-fsync"
./run.sh $ALL
TOOL=ab ./run.sh $ALL
./ramp.sh ${RAMP:-noglobe rustfs minio garage seaweedfs}
./cluster.sh ${CLUSTER:-noglobe rustfs minio garage}
node report.mjs
