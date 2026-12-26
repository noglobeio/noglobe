// The versions of one object, inside its panel.

import { useState } from "react";
import { buckets, type BucketDetail, type ObjectVersion } from "../api";
import { bytes, dateTime, relative } from "../format";
import { useAction, useData } from "../hooks";
import { Icon } from "../icons";
import { Alert, Badge, Button, ConfirmDialog, DownloadLink, Loader } from "../ui";

const isLocked = (v: ObjectVersion) => v.legal_hold || v.retention !== null;

export function Versions({ bucket: b, objectKey, onChanged }: { bucket: BucketDetail; objectKey: string; onChanged: () => void }) {
  const { data, error, reload } = useData(() => buckets.versions(b.name, objectKey), [b.name, objectKey]);
  const [removing, setRemoving] = useState<ObjectVersion | null>(null);
  const act = useAction();
  async function change(v: ObjectVersion, action: "restore" | "delete") {
    const ok = await act.run(() => buckets.changeVersion(b.name, objectKey, v.id, action));
    if (!ok) return;
    setRemoving(null);
    void reload();
    onChanged();
  }
  return (
    <div className="stack">
      <h3 className="subhead">Versions</h3>
      {act.error && !removing ? <Alert>{act.error}</Alert> : null}
      <Loader data={data} error={error}>
        {(d) => (
          <>
            <ul className="versions">
              {d.versions.map((v) => (
                <li key={v.id} className="versions__item">
                  <div className="stack stack--sm">
                    <div className="row">
                      <span title={dateTime(v.modified)}>{relative(v.modified)}</span>
                      {v.latest ? <Badge tone="info">Current</Badge> : null}
                      {v.marker ? <Badge tone="neutral">Deleted</Badge> : null}
                      {isLocked(v) ? <Badge tone="warning">Locked</Badge> : null}
                    </div>
                    <span className="muted small">
                      {v.marker ? "Delete marker" : bytes(v.size ?? 0)}
                      {v.retention ? ` · kept until ${dateTime(v.retention.until)}` : ""}
                      {v.legal_hold ? " · legal hold" : ""}
                    </span>
                    <code className="versions__id">{v.id}</code>
                  </div>
                  <div className="row row--end">
                    {!v.marker && b.can.read_versions ? <DownloadLink url={buckets.downloadUrl(b.name, objectKey, v.id)} label="Download this version" /> : null}
                    {!v.marker && !v.latest && b.can.read_versions && b.can.upload ? <Button variant="ghost" size="sm" iconOnly label="Make this the current version" busy={act.busy} icon={<Icon.Versioning />} onClick={() => void change(v, "restore")} /> : null}
                    {b.can.delete_versions ? <Button variant="ghost" size="sm" iconOnly label="Delete this version" disabled={isLocked(v)} icon={<Icon.Delete />} onClick={() => setRemoving(v)} /> : null}
                  </div>
                </li>
              ))}
            </ul>
            {d.more ? <p className="muted small">Only the newest versions are shown. An S3 client lists all of them.</p> : null}
          </>
        )}
      </Loader>
      <ConfirmDialog
        open={removing !== null}
        title="Delete this version"
        actionLabel="Delete version"
        busy={act.busy}
        error={act.error}
        onClose={() => {
          setRemoving(null);
          act.setError(null);
        }}
        onConfirm={() => removing && void change(removing, "delete")}
      >
        {removing?.latest ? "The version before it becomes the current one. " : ""}
        This version is deleted for good. This cannot be undone.
      </ConfirmDialog>
    </div>
  );
}
