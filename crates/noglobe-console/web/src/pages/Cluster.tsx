// Cluster: nodes, disks and repairs, with the two decisions only a person can
// take: a disk is lost for good, a node will not come back.

import { useEffect, useState } from "react";
import { cluster, errorText, type ClusterDisk, type ClusterInfo, type ClusterNode, type DiskCheck } from "../api";
import { bytes, count, dateTime, relative } from "../format";
import { useCan } from "../can";
import { useAction, useData } from "../hooks";
import { Icon } from "../icons";
import { Alert, Badge, Button, Card, ConfirmDialog, Loader, SettingRow, Stat, Table, Tag, type Tone } from "../ui";

const DISK_TONE: Record<ClusterDisk["status"], Tone> = { online: "success", missing: "warning", lost: "neutral" };

function seen(n: ClusterNode): string {
  if (n.online) return "now";
  if (n.last_seen_secs == null) return "not since this node started";
  const m = Math.round(n.last_seen_secs / 60);
  return m < 1 ? "less than a minute ago" : m < 120 ? `${m} min ago` : `${Math.round(m / 60)} h ago`;
}

function Space({ d }: { d: ClusterDisk }) {
  if (d.size_bytes == null || d.free_bytes == null) return <span className="muted">unknown</span>;
  return (
    <span className="row">
      {`${bytes(d.free_bytes)} free of ${bytes(d.size_bytes)}`}
      {d.accepts_data === false ? <Badge tone="warning">Full</Badge> : null}
    </span>
  );
}

/** What the state of the cluster means for the people using it. */
function Summary({ c }: { c: ClusterInfo }) {
  const { total, online, needed } = c.voters;
  if (online < needed)
    return <Alert>Only {online} of {total} nodes can be reached, and {needed} are needed. Reads and writes are refused until more nodes are back.</Alert>;
  const full = c.disks.filter((d) => d.accepts_data === false).length;
  if (full)
    return (
      <Alert tone="warning">
        {full === 1 ? "A disk has" : `${full} disks have`} too little space left and take no new data. Uploads are refused when no other disk can take them; reading and deleting go on. Add disks or delete data: the space of deleted objects is free again after about a day.
      </Alert>
    );
  if (c.leader === null) return <Alert tone="warning">The nodes are choosing a leader. This normally takes a few seconds.</Alert>;
  if (online < total)
    return (
      <Alert tone="warning">
        {online} of {total} nodes are online. Everything keeps working{online === needed ? ", but losing one more node would stop reads and writes" : ""}.
      </Alert>
    );
  if (total === 2) return <Alert tone="info">With two nodes, both are needed. Add a third so that one may fail.</Alert>;
  return null;
}

function LastCheck({ c }: { c?: DiskCheck }) {
  if (!c) return <span className="muted">Not yet</span>;
  if (!c.started_at) return <Badge tone="neutral">Waiting</Badge>;
  if (c.stopped) return <Badge tone="danger">Stopped</Badge>;
  if (!c.finished_at) return <Badge tone="info">{`Running, ${bytes(c.bytes)}`}</Badge>;
  return (
    <span className="row" title={dateTime(c.finished_at)}>
      <Badge tone={c.lost ? "danger" : c.replaced ? "warning" : "success"}>{c.lost ? `${count(c.lost)} lost` : c.replaced ? `${count(c.replaced)} replaced` : "No damage"}</Badge>
      <span className="muted small">{relative(c.finished_at)}</span>
    </span>
  );
}

/** What runs in the background, and what is only started by a person. */
function Upkeep({ c, onChanged }: { c: ClusterInfo; onChanged: () => void }) {
  const act = useAction();
  const may = useCan()("admin:ManageDisks");
  const run = (f: () => Promise<unknown>) => void act.run(f).then((ok) => ok && onChanged());
  const checks = Object.values(c.scrub.disks);
  const checking = checks.some((d) => !d.finished_at);
  const problems = checks.filter((d) => d.stopped);
  const lost = [...new Set(checks.flatMap((d) => d.lost_objects))];
  const r = c.rebalance;
  const moved = r ? `${count(r.moved)} pieces, ${bytes(r.bytes)}` : "";
  return (
    <Card title="Upkeep" icon={<Icon.Heartbeat />}>
      <div className="settings">
        {act.error ? <Alert>{act.error}</Alert> : null}
        {problems.map((d, i) => (
          <Alert key={i}>The check of a disk stopped: {d.stopped}. Make sure that the disk is mounted and healthy, then check again.</Alert>
        ))}
        {lost.length ? (
          <Alert>
            There is no good copy of these objects, restore them from a backup: <code>{lost.join(", ")}</code>
          </Alert>
        ) : null}
        <SettingRow
          icon={<Icon.ShieldCheck />}
          title="Check stored data"
          state={<Badge tone={checking ? "info" : c.scrub.days ? "success" : "neutral"}>{checking ? "Running" : c.scrub.days ? `Every ${c.scrub.days} days` : "Off"}</Badge>}
          hint="Every node reads its disks again, slowly, and replaces damaged copies from good ones."
          action={
            c.scrub.days && may ? (
              <Button variant="secondary" size="sm" busy={act.busy} disabled={checking} onClick={() => run(() => cluster.checkDisks())}>
                Check now
              </Button>
            ) : null
          }
        />
        <SettingRow
          icon={<Icon.Disks />}
          title="Spread data evenly"
          state={r?.running ? <Badge tone={r.waiting ? "warning" : "info"}>{r.waiting ? "Waiting" : "Running"}</Badge> : r?.finished_at ? <Badge tone="success">{`Done ${relative(r.finished_at)}`}</Badge> : <Badge tone="neutral">Not needed yet</Badge>}
          hint={r?.waiting ? `It goes on when everything is reachable: ${r.waiting}.` : r?.running ? `Moved so far: ${moved}.` : `Moves existing data to disks and nodes that were added. ${r?.finished_at ? `Last time: ${moved}.` : "New data is spread by itself."}`}
          action={
            may ? (
              <Button variant="secondary" size="sm" busy={act.busy} onClick={() => run(() => cluster.rebalance(!r?.running))}>
                {r?.running ? "Stop" : "Start"}
              </Button>
            ) : null
          }
        />
      </div>
    </Card>
  );
}

type Decision = { kind: "node"; node: ClusterNode } | { kind: "disk"; disk: ClusterDisk };

export function ClusterPage() {
  const { data, error, reload } = useData(() => cluster.info(), []);
  const can = useCan();
  const [ask, setAsk] = useState<Decision | null>(null);
  const [busy, setBusy] = useState(false);
  const [failed, setFailed] = useState<string | null>(null);

  useEffect(() => {
    const t = setInterval(() => void reload(), 5000);
    return () => clearInterval(t);
  }, [reload]);

  const open = (d: Decision) => {
    setFailed(null);
    setAsk(d);
  };
  const confirm = async () => {
    if (!ask) return;
    setBusy(true);
    setFailed(null);
    try {
      await (ask.kind === "node" ? cluster.removeNode(ask.node.id) : cluster.markLost(ask.disk.id));
      setAsk(null);
      await reload();
    } catch (e) {
      setFailed(errorText(e));
    } finally {
      setBusy(false);
    }
  };

  return (
    <Loader data={data} error={error}>
      {(c) => {
        const alone = c.mode === "standalone";
        const up = c.disks.filter((d) => d.status === "online").length;
        const total = c.disks.filter((d) => d.status !== "lost").length;
        return (
          <div className="stack stack--lg">
            <Summary c={c} />
            <div className="grid grid--stats">
              <Stat icon={<Icon.Nodes />} label="Nodes online" value={`${c.voters.online} of ${c.voters.total}`} tone={c.voters.online === c.voters.total ? "success" : "warning"} />
              <Stat icon={<Icon.Cluster />} label="Leader" value={c.leader === null ? "None" : `Node ${c.leader}`} tone={c.leader === null ? "warning" : undefined} />
              <Stat icon={<Icon.Disks />} label="Disks online" value={`${up} of ${total}`} tone={up === total ? "success" : "warning"} />
              <Stat icon={<Icon.ShieldCheck />} label="Waiting for repair" value={`${count(c.repair.queued)}${c.repair.more ? "+" : ""}`} tone={c.repair.queued ? "warning" : "success"} />
            </div>
            <Card title="Nodes" icon={<Icon.Nodes />} flush>
              <Table
                head={["Node", "Address", "Role", "Status", "Last seen", "Version", ""]}
                rows={c.nodes.map((n) => ({
                  key: String(n.id),
                  cells: [
                    <span className="row">
                      <strong>Node {n.id}</strong>
                      {n.this ? <Tag>this node</Tag> : null}
                    </span>,
                    n.address ? <code>{n.address}</code> : <span className="muted">local only</span>,
                    <span className="capitalize">{alone ? "standalone" : n.role}</span>,
                    <Badge tone={n.online ? "success" : "danger"}>{n.online ? "Online" : "Offline"}</Badge>,
                    <span className="muted">{seen(n)}</span>,
                    n.version ?? "–",
                    !n.online && n.role !== "not a member" && can("admin:ManageTopology") ? (
                      <Button variant="danger" size="sm" onClick={() => open({ kind: "node", node: n })}>
                        Remove
                      </Button>
                    ) : null,
                  ],
                }))}
              />
            </Card>
            <Card title="Disks" icon={<Icon.Disks />} flush>
              <Table
                head={["Disk ID", "Node", "Status", "Space", "Holds data", "Last check", ""]}
                rows={c.disks.map((d) => ({
                  key: d.id,
                  cells: [
                    <code>{d.id}</code>,
                    d.node === null ? <span className="muted">unknown</span> : `Node ${d.node}`,
                    <Badge tone={DISK_TONE[d.status]}>{d.status}</Badge>,
                    <Space d={d} />,
                    d.in_use ? "Yes" : "No",
                    <LastCheck c={c.scrub.disks[d.id]} />,
                    d.status === "missing" && can("admin:ManageDisks") ? (
                      <Button variant="danger" size="sm" onClick={() => open({ kind: "disk", disk: d })}>
                        Declare lost
                      </Button>
                    ) : null,
                  ],
                }))}
              />
            </Card>
            <Upkeep c={c} onChanged={() => void reload()} />
            {alone ? (
              <p className="muted small">This is a single server. To survive the loss of a machine, run three or more nodes.</p>
            ) : (
              <p className="muted small">
                Every object is kept on up to three nodes, and a write is confirmed once two of them have stored it durably. Missing copies are restored automatically when a node returns, or on other nodes after its disk is declared lost.
              </p>
            )}
            <ConfirmDialog
              open={ask !== null}
              title={ask?.kind === "node" ? `Remove node ${ask.node.id}` : "Declare disk lost"}
              actionLabel={ask?.kind === "node" ? "Remove node" : "Declare lost"}
              typeToConfirm={ask?.kind === "node" ? `node ${ask.node.id}` : ask?.disk.id.slice(-8)}
              busy={busy}
              error={failed}
              onConfirm={() => void confirm()}
              onClose={() => setAsk(null)}
            >
              {ask?.kind === "node" ? (
                <p>The node no longer counts towards the majority. Do this only if the machine will not come back with its data. Its disks have to be declared lost separately.</p>
              ) : (
                <p>noglobe forgets the copies on this disk and makes new ones on other nodes. This cannot be undone. If the disk may come back, wait: its copies are still valid.</p>
              )}
            </ConfirmDialog>
          </div>
        );
      }}
    </Loader>
  );
}
