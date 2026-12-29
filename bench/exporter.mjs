// CPU, memory and disk writes of the container under test, for Prometheus.
// Reads the Docker API through its socket; needs no packages.
import http from "node:http";
const docker = (path) =>
  new Promise((ok, no) =>
    http.get({ socketPath: "/var/run/docker.sock", path }, (r) => {
      let s = "";
      r.on("data", (d) => (s += d)).on("end", () => ok(JSON.parse(s)));
    }).on("error", no));
http
  .createServer(async (_, res) => {
    try {
      const list = await docker("/containers/json?filters=" + encodeURIComponent('{"label":["bench.system"]}'));
      const out = await Promise.all(
        list.map(async (c) => {
          const s = await docker(`/containers/${c.Id}/stats?stream=false&one-shot=true`);
          const l = `{system="${c.Labels["bench.system"]}",container="${c.Names[0].slice(1)}"}`;
          const wrote = (s.blkio_stats.io_service_bytes_recursive || []).filter((x) => x.op.toLowerCase() === "write").reduce((a, x) => a + x.value, 0);
          return `bench_cpu_seconds_total${l} ${s.cpu_stats.cpu_usage.total_usage / 1e9}\nbench_memory_bytes${l} ${s.memory_stats.stats?.anon ?? s.memory_stats.usage}\nbench_disk_written_bytes_total${l} ${wrote}\n`;
        }),
      );
      res.setHeader("content-type", "text/plain; version=0.0.4"); // Prometheus refuses answers without it
      res.end(out.join(""));
    } catch (e) {
      console.error(e);
      res.statusCode = 500;
      res.end("cannot read the containers\n");
    }
  })
  .listen(9900);
