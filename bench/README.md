# Benchmarks

Compares S3 servers under identical conditions: one at a time, the same CPUs and
memory, a fresh volume on the same disk, the same requests, and a load generator
with CPUs of its own. Needs Docker with 8 CPUs, 10 GB of memory and 40 GB of
disk, and Node.js.

```sh
docker build -t noglobe:dev ..
docker compose up -d                                  # Grafana on http://localhost:3300
./run.sh noglobe rustfs minio seaweedfs garage        # speed, with Grafana k6
PYTHON=python3 TOOL=ab ./run.sh noglobe rustfs        # speed, with ApacheBench
cargo build --release -p s3-load                      # on Linux; put it in tmp/
./ramp.sh noglobe rustfs minio seaweedfs garage       # limits: raise the load until it breaks
```

| File | |
|---|---|
| `run.sh` | starts each server and measures it |
| `s3.js` | the k6 test: reads, writes, listings and more, each on its own |
| `ramp.sh`, `load/` | more and more connections, until most requests fail or the server dies |
| `compose.yaml`, `grafana/`, `exporter.mjs` | live dashboards, CPU, memory and disk of the server |

`garage-fsync` and `seaweedfs-fsync` are the same programs with flushing switched
on. By default those two confirm a write before it is on stable storage, which is
faster and loses the last writes in a power failure; noglobe always flushes.

All systems run with one data directory and otherwise default settings. Results
from a virtual machine on a laptop show how systems compare there, not what they
reach on servers.
