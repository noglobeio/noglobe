import { useMemo, useState } from "react";
import { buckets, type BucketDetail, type BucketSummary } from "../api";
import { bytes, count, dateTime, relative } from "../format";
import { useAction, useData } from "../hooks";
import { Icon } from "../icons";
import { navigate } from "../router";
import { Alert, Art, Badge, Breadcrumbs, Button, Card, ConfirmDialog, EntityHeader, Field, KeyValue, Link, Loader, Modal, SearchField, Stat, Table, Tabs, TextArea, Toolbar } from "../ui";
import { Browser, Uploads } from "./Objects";

const page = (name: string) => `/buckets/${encodeURIComponent(name)}`;

export function Buckets() {
  const { data, error } = useData(() => buckets.list(), []);
  const [q, setQ] = useState("");
  const [creating, setCreating] = useState(false);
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
                        b.has_policy ? <Badge tone="info">Bucket policy</Badge> : <span className="muted">User policies only</span>,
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
        void act.run(() => buckets.create(name.trim())).then((ok) => {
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
      </div>
    </Modal>
  );
}

export function BucketPage({ name }: { name: string }) {
  const { data, error, reload } = useData(() => buckets.get(name), [name]);
  const [tab, setTab] = useState("objects");
  return (
    <div className="stack stack--lg">
      <Breadcrumbs items={[{ label: "Buckets", to: "/buckets" }, { label: name }]} />
      <Loader data={data} error={error}>
        {(b) => (
          <>
            <EntityHeader
              icon={<Icon.Buckets />}
              title={b.name}
              badges={b.has_policy ? <Badge tone="info">Bucket policy</Badge> : null}
              meta={`${count(b.objects)} ${b.objects === 1 ? "object" : "objects"} · ${bytes(b.bytes)} · created ${relative(b.created_at)}`}
            />
            <Tabs
              label="Bucket sections"
              value={tab}
              onChange={setTab}
              options={[
                { value: "objects", label: "Objects" },
                ...(b.can.list_uploads ? [{ value: "uploads", label: b.uploads ? `Unfinished uploads (${count(b.uploads)})` : "Unfinished uploads" }] : []),
                ...(b.can.read_policy ? [{ value: "policy", label: "Access policy" }] : []),
                { value: "settings", label: "Settings" },
              ]}
            />
            {tab === "objects" ? <Browser bucket={b} onChanged={() => void reload()} /> : null}
            {tab === "uploads" ? <Uploads bucket={b.name} onChanged={() => void reload()} /> : null}
            {tab === "policy" ? <PolicyTab bucket={b} onChanged={() => void reload()} /> : null}
            {tab === "settings" ? <Settings bucket={b} /> : null}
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
            <li>Anonymous access is not available: every request must be signed.</li>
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

function Settings({ bucket: b }: { bucket: BucketDetail }) {
  const [deleting, setDeleting] = useState(false);
  const act = useAction();
  const d = b.durability;
  const durability =
    d.kind === "replicated" ? (
      d.copies > 1 ? (
        <Badge tone="success">{`${d.copies} copies on different disks`}</Badge>
      ) : (
        <Badge tone="warning">Single copy: a disk failure loses data</Badge>
      )
    ) : (
      <Badge tone="success">{`Erasure coded ${d.data}+${d.parity}`}</Badge>
    );
  return (
    <div className="stack stack--lg">
      <Card title="Properties" icon={<Icon.Info />}>
        <KeyValue
          items={[
            ["Address", <code>{`${window.location.origin}/${b.name}`}</code>],
            ["Region", <code>{b.region}</code>],
            ["Durability", durability],
            ["Created", dateTime(b.created_at)],
          ]}
        />
      </Card>
      {b.can.delete_bucket ? (
        <Card title="Delete bucket" icon={<Icon.Delete />}>
          <div className="row row--between">
            <p className="muted small">{b.objects || b.uploads ? "Only an empty bucket can be deleted. Delete its objects and unfinished uploads first." : "The bucket is empty. Its name becomes available again."}</p>
            <Button variant="danger" size="sm" icon={<Icon.Delete />} disabled={b.objects > 0 || b.uploads > 0} onClick={() => setDeleting(true)}>
              Delete bucket
            </Button>
          </div>
        </Card>
      ) : null}
      <ConfirmDialog
        open={deleting}
        title="Delete bucket"
        actionLabel="Delete bucket"
        typeToConfirm={b.name}
        busy={act.busy}
        error={act.error}
        onClose={() => {
          setDeleting(false);
          act.setError(null);
        }}
        onConfirm={() => void act.run(() => buckets.remove(b.name)).then((ok) => ok && navigate("/buckets"))}
      >
        Its policy and settings are removed as well. This cannot be undone.
      </ConfirmDialog>
    </div>
  );
}
