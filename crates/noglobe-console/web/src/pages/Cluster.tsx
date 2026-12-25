// Cluster: nodes, disks and repairs, with the two decisions only a person can
// take: a disk is lost for good, a node will not come back.

import { useEffect, useState } from "react";
import { cluster, errorText, type ClusterDisk, type ClusterInfo, type ClusterNode } from "../api";
import { count } from "../format";
import { useData } from "../hooks";
import { Icon } from "../icons";
import { Alert, Badge, Button, Card, ConfirmDialog, Loader, Stat, Table, Tag, type Tone } from "../ui";

const DISK_TONE: Record<ClusterDisk["status"], Tone> = { online: "success", missing: "warning", lost: "neutral" };

function seen(n: ClusterNode): string {
  if (n.online) return "now";
  if (n.last_seen_secs == null) return "not since this node started";
  const m = Math.round(n.last_seen_secs / 60);
  return m < 1 ? "less than a minute ago" : m < 120 ? `${m} min ago` : `${Math.round(m / 60)} h ago`;
}

/** What the state of the cluster means for the people using it. */
function Summary({ c }: { c: ClusterInfo }) {
  const { total, online, needed } = c.voters;
  if (online < needed)
    return <Alert>Only {online} of {total} nodes can be reached, and {needed} are needed. Reads and writes are refused until more nodes are back.</Alert>;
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

type Decision = { kind: "node"; node: ClusterNode } | { kind: "disk"; disk: ClusterDisk };

export function ClusterPage() {
  const { data, error, reload } = useData(() => cluster.info(), []);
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
                    !n.online && n.role !== "not a member" ? (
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
                head={["Disk ID", "Node", "Status", "Holds data", ""]}
                rows={c.disks.map((d) => ({
                  key: d.id,
                  cells: [
                    <code>{d.id}</code>,
                    d.node === null ? <span className="muted">unknown</span> : `Node ${d.node}`,
                    <Badge tone={DISK_TONE[d.status]}>{d.status}</Badge>,
                    d.in_use ? "Yes" : "No",
                    d.status === "missing" ? (
                      <Button variant="danger" size="sm" onClick={() => open({ kind: "disk", disk: d })}>
                        Declare lost
                      </Button>
                    ) : null,
                  ],
                }))}
              />
            </Card>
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
