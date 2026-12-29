import { useEffect, useState } from "react";
import { api, errorText, type SystemInfo } from "../api";
import { Icon } from "../icons";
import { Alert, Badge, Card, CopyButton, KeyValue, Ring, Spinner, Stat, Table } from "../ui";
import { FirstSteps } from "./FirstSteps";

export function Overview({ user }: { user: string }) {
  const [info, setInfo] = useState<SystemInfo | null>(null);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    api.systemInfo().then(setInfo, (e) => setError(errorText(e)));
  }, []);

  if (error) return <Alert>{error}</Alert>;
  if (!info) return <Spinner large />;

  const healthy = info.disks.filter((d) => d.superblock.state === "healthy").length;
  const allHealthy = healthy === info.disks.length;
  const mode = info.mode.charAt(0).toUpperCase() + info.mode.slice(1);

  return (
    <div className="stack stack--lg">
      <FirstSteps user={user} />
      <div className="grid grid--stats">
        <Stat icon={<Icon.Version />} label="Version" value={info.version} />
        <Stat icon={<Icon.ModeStandalone />} label="Mode" value={mode} />
        <Stat icon={<Icon.Disks />} label="Disks" value={`${healthy} of ${info.disks.length} healthy`} tone={allHealthy ? "success" : "warning"} />
        <Stat icon={<Icon.S3Api />} label="S3 API" value={info.s3_operations_implemented ? "Online" : "Not available"} tone={info.s3_operations_implemented ? "success" : undefined} />
      </div>
      <div className="grid grid--2">
        <Card title="Storage health" icon={<Icon.Disks />}>
          <div className="media">
            <Ring value={healthy} max={info.disks.length} label="disks healthy" />
            <div className="media__body stack stack--sm">
              {allHealthy ? <Badge tone="success">All disks healthy</Badge> : <Badge tone="warning">Attention needed</Badge>}
              <p className="muted small">Both superblock copies are verified when each disk is opened. Disks are never formatted automatically.</p>
            </div>
          </div>
        </Card>
        <Card title="Cluster" icon={<Icon.Cluster />}>
          <KeyValue
            items={[
              [
                "Cluster ID",
                <>
                  <code>{info.cluster_id}</code>
                  <CopyButton value={info.cluster_id} label="Copy cluster ID" />
                </>,
              ],
              ["Mode", mode],
              ["Identity", info.iam_bootstrapped ? <Badge tone="success">Bootstrapped</Badge> : <Badge tone="warning">Not bootstrapped</Badge>],
            ]}
          />
        </Card>
      </div>
      <Card title="Disks" icon={<Icon.Nodes />} flush>
        <Table
          head={["Path", "Disk ID", "Format", "Superblock"]}
          rows={info.disks.map((d) => ({
            key: d.disk_id,
            cells: [
              <code>{d.path}</code>,
              <code className="muted">{d.disk_id}</code>,
              `v${d.format_version}`,
              <Badge tone={d.superblock.state === "healthy" ? "success" : "warning"}>{d.superblock.state}</Badge>,
            ],
          }))}
        />
      </Card>
    </div>
  );
}
