import { useEffect, useMemo, useState } from "react";
import { buckets, type BucketDetail, type BucketSummary } from "../api";
import { useCan } from "../can";
import { bytes, count, dateTime, relative } from "../format";
import { useAction, useData } from "../hooks";
import { Icon } from "../icons";
import { navigate, takeHash } from "../router";
import { Alert, Art, Badge, Breadcrumbs, Button, Card, Checkbox, ConfirmDialog, EntityHeader, Field, Link, Loader, Modal, SearchField, Stat, Table, Tabs, TextArea, Toolbar } from "../ui";
import { ConnectDialog } from "./Connect";
import { UploadFormDialog } from "./UploadForm";
import { Deleted, Lifecycle, Settings } from "./BucketSettings";
import { Forwarding } from "./Forwarding";
import { Browser, Uploads } from "./Objects";
import { SharingTab } from "./Sharing";

const page = (name: string) => `/buckets/${encodeURIComponent(name)}`;

export function Buckets() {
  const { data, error } = useData(() => buckets.list(), []);
  const [q, setQ] = useState("");
  const [creating, setCreating] = useState(false);
  useEffect(() => {
    if (takeHash("create")) setCreating(true);
  }, []);
  const shown = useMemo(() => (data?.buckets ?? []).filter((b) => b.name.includes(q.trim().toLowerCase())), [data, q]);
  const total = (f: (b: BucketSummary) => number) => (data?.buckets ?? []).reduce((n, b) => n + f(b), 0);
  const create = (
    <Button icon={<Icon.Add />} onClick={() => setCreating(true)}>
      Create bucket
    </Button>
  );

  return (
    <div className="stack stack--lg">
      <Loader data={data} error={error}>
        {(d) =>
          d.buckets.length ? (
            <>
              <div className="grid grid--stats">
                <Stat icon={<Icon.Buckets />} label="Buckets" value={count(d.buckets.length)} />
                <Stat icon={<Icon.Objects />} label="Objects" value={count(total((b) => b.objects))} />
                <Stat icon={<Icon.Disks />} label="Stored data" value={bytes(total((b) => b.bytes))} />
              </div>
              <Toolbar>
                <SearchField value={q} onChange={setQ} placeholder="Search buckets" />
                {d.can_create ? create : null}
              </Toolbar>
              <Card flush>
                {shown.length ? (
                  <Table
                    head={["Bucket", "Objects", "Size", "Access", "Created"]}
                    rows={shown.map((b) => ({
                      key: b.name,
                      cells: [
                        <div className="row">
                          <Icon.Buckets className="row__icon" />
                          <Link to={page(b.name)} strong>
                            {b.name}
                          </Link>
                        </div>,
                        count(b.objects),
                        bytes(b.bytes),
                        <div className="row">
                          {b.public ? <Badge tone="warning">{b.public === "all" ? "Public" : "Partly public"}</Badge> : null}
                          {b.has_policy ? <Badge tone="info">Bucket policy</Badge> : null}
                          {b.public || b.has_policy ? null : <span className="muted">User policies only</span>}
                        </div>,
                        <span title={dateTime(b.created_at)}>{relative(b.created_at)}</span>,
                      ],
                    }))}
                  />
                ) : (
                  <div className="empty-art">
                    <Art name="no-results" />
                    <p className="muted">No bucket matches “{q}”.</p>
                  </div>
                )}
              </Card>
            </>
          ) : (
            <Card>
              <div className="empty-art">
                <Art name="empty-buckets" />
                <h2 className="subhead">No buckets yet</h2>
                <p className="muted">A bucket holds your objects. Create one here or with any S3 client.</p>
                {d.can_create ? create : null}
              </div>
            </Card>
          )
        }
      </Loader>
      <CreateBucket open={creating} onClose={() => setCreating(false)} />
    </div>
  );
}

function CreateBucket({ open, onClose }: { open: boolean; onClose: () => void }) {
  const [name, setName] = useState("");
  const [versioning, setVersioning] = useState(false);
  const [lock, setLock] = useState(false);
  const [encryption, setEncryption] = useState(false);
  const act = useAction();
  function close() {
    setName("");
    act.setError(null);
    onClose();
  }
  return (
    <Modal
      open={open}
      title="Create bucket"
      onClose={close}
      onSubmit={() =>
        void act.run(() => buckets.create(name.trim(), { versioning: versioning || lock, object_lock: lock, encryption })).then((ok) => {
          if (ok) navigate(page(name.trim()));
        })
      }
      footer={
        <>
          <Button variant="secondary" onClick={close}>
            Cancel
          </Button>
          <Button type="submit" busy={act.busy} disabled={!name.trim()} icon={<Icon.Buckets />}>
            Create bucket
          </Button>
        </>
      }
    >
      <div className="stack">
        {act.error ? <Alert>{act.error}</Alert> : null}
        <Field label="Bucket name" autoFocus required className="mono" autoComplete="off" spellCheck={false} minLength={3} maxLength={63} value={name} onChange={(e) => setName(e.target.value)} hint="3–63 characters: lowercase letters, digits, dots and hyphens. The name cannot be changed later." />
        <div className="stack stack--sm">
          <Checkbox label="Keep old versions, so deleted objects can be restored" checked={versioning || lock} disabled={lock} onChange={setVersioning} />
          <Checkbox label="Encrypt new objects on disk" checked={encryption} onChange={setEncryption} />
          <Checkbox label="Allow versions to be locked against deletion (permanent)" checked={lock} onChange={setLock} />
        </div>
      </div>
    </Modal>
  );
}

export function BucketPage({ name, user }: { name: string; user: string }) {
  const { data, error, reload } = useData(() => buckets.get(name), [name]);
  const [tab, setTab] = useState("objects");
  const [connecting, setConnecting] = useState(false);
  const [forming, setForming] = useState(false);
  const can = useCan();
  return (
    <div className="stack stack--lg">
      <Breadcrumbs items={[{ label: "Buckets", to: "/buckets" }, { label: name }]} />
      <Loader data={data} error={error}>
        {(b) => (
          <>
            <EntityHeader
              icon={<Icon.Buckets />}
              title={b.name}
              badges={
                <>
                  {b.public ? <Badge tone="warning">{b.public === "all" ? "Public" : "Partly public"}</Badge> : null}
                  {b.versioning === "enabled" ? <Badge tone="info">Versioning</Badge> : null}
                  {b.object_lock ? <Badge tone="info">Object lock</Badge> : null}
                  {b.encryption.enabled ? <Badge tone="info">Encrypted</Badge> : null}
                  {b.has_policy ? <Badge tone="info">Bucket policy</Badge> : null}
                </>
              }
              actions={
                can("iam:CreateServiceAccount") ? (
                  <>
                    <Button variant="secondary" icon={<Icon.Upload />} onClick={() => setForming(true)}>
                      Upload form
                    </Button>
                    <Button variant="secondary" icon={<Icon.AccessKeys />} onClick={() => setConnecting(true)}>
                      Connect an application
                    </Button>
                  </>
                ) : null
              }
              meta={`${count(b.objects)} ${b.versioning !== "off" ? (b.objects === 1 ? "version" : "versions") : b.objects === 1 ? "object" : "objects"} · ${bytes(b.bytes)} · created ${relative(b.created_at)}`}
            />
            <Tabs
              label="Bucket sections"
              value={tab}
              onChange={setTab}
              options={[
                { value: "objects", label: "Objects" },
                ...(b.can.list_uploads ? [{ value: "uploads", label: b.uploads ? `Unfinished uploads (${count(b.uploads)})` : "Unfinished uploads" }] : []),
                ...(b.sharing || b.public ? [{ value: "sharing", label: "Sharing" }] : []),
                ...(b.can.read_policy ? [{ value: "policy", label: "Access policy" }] : []),
                ...(b.versioning !== "off" && b.can.list_versions ? [{ value: "deleted", label: "Deleted objects" }] : []),
                ...(b.can.read_lifecycle ? [{ value: "lifecycle", label: "Lifecycle" }] : []),
                ...(b.can.read_replication || b.can.read_notifications ? [{ value: "forwarding", label: "Replication & events" }] : []),
                { value: "settings", label: "Settings" },
              ]}
            />
            {connecting ? <ConnectDialog bucket={b} user={user} onClose={() => setConnecting(false)} /> : null}
            {forming ? <UploadFormDialog bucket={b} user={user} onClose={() => setForming(false)} /> : null}
            {tab === "objects" ? <Browser bucket={b} onChanged={() => void reload()} /> : null}
            {tab === "uploads" ? <Uploads bucket={b.name} onChanged={() => void reload()} /> : null}
            {tab === "sharing" ? <SharingTab bucket={b} onChanged={() => void reload()} /> : null}
            {tab === "policy" ? <PolicyTab bucket={b} onChanged={() => void reload()} /> : null}
            {tab === "deleted" ? <Deleted bucket={b} onChanged={() => void reload()} /> : null}
            {tab === "lifecycle" ? <Lifecycle bucket={b} /> : null}
            {tab === "forwarding" ? <Forwarding bucket={b} /> : null}
            {tab === "settings" ? <Settings bucket={b} onChanged={() => void reload()} /> : null}
          </>
        )}
      </Loader>
    </div>
  );
}

const sample = (bucket: string, principal: unknown, actions: string[], readOnly: boolean) =>
  JSON.stringify(
    {
      Version: "2012-10-17",
      Statement: [
        { Sid: "Objects", Effect: "Allow", Principal: principal, Action: actions, Resource: [`arn:noglobe:s3:::${bucket}/*`] },
        ...(readOnly ? [{ Sid: "List", Effect: "Allow", Principal: principal, Action: ["s3:ListBucket"], Resource: [`arn:noglobe:s3:::${bucket}`] }] : []),
      ],
    },
    null,
    2,
  );

function PolicyTab({ bucket, onChanged }: { bucket: BucketDetail; onChanged: () => void }) {
  const { data, error } = useData(() => buckets.policy(bucket.name), [bucket.name]);
  return (
    <Loader data={data} error={error}>
      {(d) => <PolicyForm bucket={bucket} saved={d.document} onChanged={onChanged} />}
    </Loader>
  );
}

function PolicyForm({ bucket, saved, onChanged }: { bucket: BucketDetail; saved: string | null; onChanged: () => void }) {
  const [text, setText] = useState(saved ?? "");
  const [stored, setStored] = useState(saved);
  const [removing, setRemoving] = useState(false);
  const act = useAction();
  const edit = bucket.can.write_policy;
  return (
    <div className="grid grid--editor">
      <Card
        title="Bucket policy"
        icon={<Icon.Policies />}
        actions={
          edit ? (
            <div className="row">
              {stored !== null ? (
                <Button variant="ghost" size="sm" icon={<Icon.Delete />} onClick={() => setRemoving(true)}>
                  Remove
                </Button>
              ) : null}
              <Button
                size="sm"
                busy={act.busy}
                disabled={!text.trim() || text === stored}
                onClick={() =>
                  void act.run(() => buckets.putPolicy(bucket.name, text)).then((ok) => {
                    if (ok) {
                      setStored(text);
                      onChanged();
                    }
                  })
                }
              >
                Save policy
              </Button>
            </div>
          ) : null
        }
      >
        <div className="stack">
          {act.error && !removing ? <Alert>{act.error}</Alert> : null}
          <TextArea label="Policy document (JSON)" code rows={20} value={text} readOnly={!edit} invalid={!!act.error} onChange={setText} />
        </div>
      </Card>
      <Card title="How it works" icon={<Icon.Info />}>
        <div className="stack">
          <ul className="hints">
            <li>Adds to what user and group policies allow; a Deny here always wins.</li>
            <li>
              <code>Principal</code> names who it applies to, e.g. <code>arn:noglobe:iam:::user/alice</code>. <code>"*"</code> means every signed-in user.
            </li>
            <li>People without an account read only what is made public or shared with a link, under Sharing. A Deny for <code>"*"</code> applies to them too.</li>
            <li>The root user is never locked out.</li>
          </ul>
          {edit ? (
            <div className="stack stack--sm">
              <Button variant="secondary" size="sm" block onClick={() => setText(sample(bucket.name, "*", ["s3:GetObject"], true))}>
                Example: all users can read
              </Button>
              <Button variant="secondary" size="sm" block onClick={() => setText(sample(bucket.name, { AWS: ["arn:noglobe:iam:::user/alice"] }, ["s3:GetObject", "s3:PutObject", "s3:DeleteObject"], false))}>
                Example: one user can write
              </Button>
            </div>
          ) : null}
        </div>
      </Card>
      <ConfirmDialog
        open={removing}
        title="Remove bucket policy"
        actionLabel="Remove policy"
        busy={act.busy}
        error={act.error}
        onClose={() => {
          setRemoving(false);
          act.setError(null);
        }}
        onConfirm={() =>
          void act.run(() => buckets.deletePolicy(bucket.name)).then((ok) => {
            if (ok) {
              setRemoving(false);
              setStored(null);
              setText("");
              onChanged();
            }
          })
        }
      >
        Access to this bucket will be decided by user and group policies alone.
      </ConfirmDialog>
    </div>
  );
}
