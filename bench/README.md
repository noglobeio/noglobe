# Benchmarks

Measures noglobe: a fixed number of CPUs, a fresh volume, and a load generator with
CPUs of its own. The scripts can also start other S3 servers under the same conditions,
for a comparison on your hardware. Needs Docker with 8 CPUs, 10 GB of memory and 40 GB of
disk, and Node.js.

```sh
docker pull noglobe/noglobe && docker tag noglobe/noglobe noglobe:dev
docker compose up -d                                  # Grafana on http://localhost:3300
./run.sh noglobe                                      # speed, with Grafana k6
PYTHON=python3 TOOL=ab ./run.sh noglobe               # speed, with ApacheBench
cargo build --release -p s3-load                      # on Linux; put it in tmp/
./ramp.sh noglobe                                     # limits: raise the load until it breaks
./cluster.sh noglobe                                  # four nodes, one of them killed under load
./usage.sh                                            # processor time, memory and disk per request
node report.mjs && node tables.mjs                    # results/report.csv, and the tables for the wiki
```

`PYTHON=python3 ./final.sh` does all of this in order and takes about
half an hour.
**Use a computer that is plugged in and does nothing else.** On battery, a laptop
can lose half its speed; results from before and after such a change must not be compared.

| File | |
|---|---|
| `run.sh` | starts each server and measures it |
| `s3.js` | the k6 test: reads, writes, listings and more, each on its own |
| `ramp.sh`, `load/` | more and more connections, until most requests fail or the server dies |
| `cluster.sh` | four nodes with one CPU and 1 GiB each |
| `failover.sh` | the longest wait of noglobe when the leader or another node dies |
| `profile.sh`, `profile-cluster.sh` | CPU time, context switches, flushes and memory per request; call stacks with `perf` |
| `pressure-cluster.sh`, `memory.sh` | memory of noglobe under many large uploads, and afterwards |
| `report.mjs`, `tables.mjs` | one CSV of everything, and tables from it |
| `compose.yaml`, `grafana/`, `exporter.mjs` | live dashboards, CPU, memory and disk of the server |

`garage-fsync` and `seaweedfs-fsync` are the same programs with flushing switched
on. By default those two confirm a write before it is on stable storage, which is
faster and loses the last writes in a power failure; noglobe always flushes.

`run.sh`, `ramp.sh` and `cluster.sh` also take `minio`, `rustfs`, `garage` and `seaweedfs`
(the last not for clusters), each with one data directory and otherwise default settings.
Results from a virtual machine on a laptop do not show what servers reach.
