// Settings of one bucket: protection, lifecycle rules, deletion. Also the
// list of deleted objects, which versioning makes recoverable.

import { useState, type ReactNode } from "react";
import { buckets, type BucketDetail, type CorsRule, type DeletedObject, type LifecycleRule, type ObjectLock } from "../api";
import { bytes, count, dateTime, relative } from "../format";
import { useAction, useData } from "../hooks";
import { Icon } from "../icons";
import { navigate } from "../router";
import { Alert, Badge, Button, Card, Checkbox, ConfirmDialog, Empty, Field, KeyValue, ListEditor, Loader, Modal, Segmented, Select, SettingRow, Table, Tag, TagEditor } from "../ui";

type Props = { bucket: BucketDetail; onChanged: () => void };

export function Settings({ bucket: b, onChanged }: Props) {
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
  const large = b.durability_large;
  return (
    <div className="stack stack--lg">
      <Card title="Properties" icon={<Icon.Info />}>
        <KeyValue
          items={[
            ["Address", <code>{`${window.location.origin}/${b.name}`}</code>],
            ["Region", <code>{b.region}</code>],
            ["Durability", durability],
            ...(large.kind === "erasure-coded" && d.kind === "replicated" ? [["Objects over 1 MiB", <Badge tone="success">{`Erasure coded ${large.data}+${large.parity}: any ${large.parity} nodes may fail`}</Badge>] as [string, ReactNode]] : []),
            ["Created", dateTime(b.created_at)],
          ]}
        />
      </Card>
      <Protection bucket={b} onChanged={onChanged} />
      {b.cors ? <WebAccess bucket={b} rules={b.cors} onChanged={onChanged} /> : null}
      {b.tags && (b.can.write_tags || Object.keys(b.tags).length) ? <BucketTags bucket={b} onChanged={onChanged} /> : null}
      {b.can.delete_bucket ? (
        <Card title="Delete bucket" icon={<Icon.Delete />}>
          <div className="row row--between">
            <p className="muted small">{b.objects || b.uploads ? "Only an empty bucket can be deleted. Delete its objects, their versions and unfinished uploads first." : "The bucket is empty. Its name becomes available again."}</p>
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

function BucketTags({ bucket: b, onChanged }: Props) {
  const act = useAction();
  const tags = b.tags ?? {};
  return (
    <Card title="Tags" icon={<Icon.Filter />}>
      <div className="stack">
        {act.error ? <Alert>{act.error}</Alert> : null}
        {b.can.write_tags ? <TagEditor label="Add tag" tags={tags} onChange={(t) => void act.run(() => buckets.setTags(b.name, t)).then((ok) => ok && onChanged())} /> : <KeyValue items={Object.entries(tags)} />}
      </div>
    </Card>
  );
}

function WebAccess({ bucket: b, rules, onChanged }: Props & { rules: CorsRule[] }) {
  const [editing, setEditing] = useState<number | null>(null);
  const act = useAction();
  const save = (next: CorsRule[]) =>
    act.run(() => buckets.setCors(b.name, next)).then((ok) => {
      if (ok) onChanged();
      return ok;
    });
  return (
    <Card
      flush
      title="Access from web pages (CORS)"
      icon={<Icon.Network />}
      actions={
        b.can.write_cors ? (
          <Button size="sm" icon={<Icon.Add />} onClick={() => setEditing(-1)}>
            Add rule
          </Button>
        ) : null
      }
    >
      {act.error && editing === null ? <Alert>{act.error}</Alert> : null}
      {rules.length ? (
        <Table
          head={["Pages from", "May", "Headers", ""]}
          rows={rules.map((r, i) => ({
            key: `${i} ${r.id}`,
            cells: [
              <div className="stack stack--sm">{r.origins.map((o) => <code key={o} className="mono">{o}</code>)}</div>,
              <div className="row">{r.methods.map((m) => <Tag key={m}>{m}</Tag>)}</div>,
              r.headers.length ? <code className="mono">{r.headers.join(", ")}</code> : <span className="muted">Only simple ones</span>,
              b.can.write_cors ? (
                <div className="row row--end">
                  <Button variant="ghost" size="sm" iconOnly label={`Edit rule ${i + 1}`} icon={<Icon.Edit />} onClick={() => setEditing(i)} />
                  <Button variant="ghost" size="sm" iconOnly label={`Delete rule ${i + 1}`} icon={<Icon.Delete />} busy={act.busy} onClick={() => void save(rules.filter((_, j) => j !== i))} />
                </div>
              ) : null,
            ],
          }))}
        />
      ) : (
        <Empty icon={<Icon.Network />}>Scripts of other web sites cannot use this bucket. Add a rule if a web application uploads or loads objects directly.</Empty>
      )}
      {editing !== null ? (
        <CorsDialog
          rule={rules[editing]}
          busy={act.busy}
          error={act.error}
          onClose={() => {
            setEditing(null);
            act.setError(null);
          }}
          onSave={(r) => void save(editing < 0 ? [...rules, r] : rules.map((o, i) => (i === editing ? r : o))).then((ok) => ok && setEditing(null))}
        />
      ) : null}
    </Card>
  );
}

const METHODS = ["GET", "HEAD", "PUT", "POST", "DELETE"];

function CorsDialog({ rule, busy, error, onClose, onSave }: { rule?: CorsRule; busy: boolean; error: string | null; onClose: () => void; onSave: (r: CorsRule) => void }) {
  const [origins, setOrigins] = useState(rule?.origins ?? []);
  const [methods, setMethods] = useState(rule?.methods ?? ["GET", "HEAD"]);
  const [headers, setHeaders] = useState(rule?.headers ?? ["*"]);
  const [expose, setExpose] = useState(rule?.expose ?? ["ETag"]);
  const [age, setAge] = useState(rule?.max_age?.toString() ?? "3600");
  return (
    <Modal
      open
      wide
      title={rule ? "Edit rule for web pages" : "Add rule for web pages"}
      onClose={onClose}
      onSubmit={() => onSave({ id: rule?.id ?? "", origins, methods, headers, expose, max_age: age.trim() ? Number(age) : null })}
      footer={
        <>
          <Button variant="secondary" onClick={onClose}>
            Cancel
          </Button>
          <Button type="submit" busy={busy} disabled={!origins.length || !methods.length} icon={<Icon.Network />}>
            Save rule
          </Button>
        </>
      }
    >
      <div className="stack stack--lg">
        {error ? <Alert>{error}</Alert> : null}
        <ListEditor label="Origin of the pages" items={origins} onChange={setOrigins} placeholder="https://app.example.com" empty="Add at least one. A * stands for any text." />
        <div className="stack stack--sm" role="group" aria-label="They may">
          <h3 className="subhead">They may</h3>
          <div className="row">
            {METHODS.map((m) => (
              <Checkbox key={m} label={m} checked={methods.includes(m)} onChange={(on) => setMethods(METHODS.filter((x) => (x === m ? on : methods.includes(x))))} />
            ))}
          </div>
        </div>
        <ListEditor label="Request headers they may send" items={headers} onChange={setHeaders} placeholder="content-type" empty="Only simple headers" />
        <ListEditor label="Response headers they may read" items={expose} onChange={setExpose} placeholder="ETag" empty="Only simple headers" />
        <Field label="Browsers remember this for (seconds)" type="number" min={0} max={86400} value={age} onChange={(e) => setAge(e.target.value)} />
        <p className="muted small">This does not give access to anybody: requests still need a signature, unless the object is public or opened with a link.</p>
      </div>
    </Modal>
  );
}

const lockText = (l: ObjectLock) => {
  const d = l.default;
  if (!d) return "On, without a default retention";
  const unit = d.years ? (d.period === 1 ? "year" : "years") : d.period === 1 ? "day" : "days";
  return `New versions are kept for ${count(d.period)} ${unit} (${d.mode.toLowerCase()})`;
};

function Protection({ bucket: b, onChanged }: Props) {
  const [locking, setLocking] = useState(false);
  const act = useAction();
  const change = (f: () => Promise<unknown>) => void act.run(f).then((ok) => ok && onChanged());
  const on = b.versioning === "enabled";
  return (
    <Card title="Protection" icon={<Icon.ShieldCheck />}>
      <div className="settings">
        {act.error ? <Alert>{act.error}</Alert> : null}
        <SettingRow
          icon={<Icon.Versioning />}
          title="Versioning"
          state={<Badge tone={on ? "success" : "neutral"}>{on ? "On" : b.versioning === "suspended" ? "Suspended" : "Off"}</Badge>}
          hint="Overwritten and deleted objects are kept as older versions and can be restored. They take up space until a lifecycle rule or you delete them."
          action={
            b.can.write_versioning && !(on && b.object_lock) ? (
              <Button variant="secondary" size="sm" busy={act.busy} onClick={() => change(() => buckets.setVersioning(b.name, !on))}>
                {on ? "Suspend" : "Turn on"}
              </Button>
            ) : null
          }
        />
        <SettingRow
          icon={<Icon.Encryption />}
          title="Encryption at rest"
          state={<Badge tone={b.encryption.enabled ? "success" : "neutral"}>{b.encryption.enabled ? "On" : "Off"}</Badge>}
          hint={b.encryption.by_server ? "The server is configured to encrypt all new objects (AES-256-GCM)." : "New objects are encrypted on disk (AES-256-GCM). Objects that exist stay as they are."}
          action={
            b.can.write_encryption && !b.encryption.by_server ? (
              <Button variant="secondary" size="sm" busy={act.busy} onClick={() => change(() => buckets.setEncryption(b.name, !b.encryption.enabled))}>
                {b.encryption.enabled ? "Turn off" : "Turn on"}
              </Button>
            ) : null
          }
        />
        <SettingRow
          icon={<Icon.ObjectLock />}
          title="Object lock"
          state={<Badge tone={b.object_lock ? "success" : "neutral"}>{b.object_lock ? "On" : "Off"}</Badge>}
          hint={b.object_lock ? `${lockText(b.object_lock)}. ${b.object_lock.default?.mode === "COMPLIANCE" ? "Nobody can delete a locked version before the time is over." : "Deleting a version locked in governance mode takes a special permission."}` : "Protects versions from deletion for a set time (WORM). Needs versioning, and cannot be turned off again."}
          action={
            b.can.write_object_lock ? (
              <Button variant="secondary" size="sm" onClick={() => setLocking(true)}>
                {b.object_lock ? "Change" : "Turn on"}
              </Button>
            ) : null
          }
        />
      </div>
      {locking ? <LockDialog bucket={b} onClose={() => setLocking(false)} onChanged={onChanged} /> : null}
    </Card>
  );
}

function LockDialog({ bucket: b, onClose, onChanged }: Props & { onClose: () => void }) {
  const d = b.object_lock?.default;
  const [kind, setKind] = useState<string>(d ? d.mode : "none");
  const [period, setPeriod] = useState(String(d?.period ?? 30));
  const [unit, setUnit] = useState(d?.years ? "years" : "days");
  const act = useAction();
  const save = () =>
    act.run(() => buckets.setObjectLock(b.name, { default: kind === "none" ? null : { mode: kind as "GOVERNANCE" | "COMPLIANCE", period: Number(period), years: unit === "years" } }));
  return (
    <Modal
      open
      title={b.object_lock ? "Change object lock" : "Turn on object lock"}
      onClose={onClose}
      onSubmit={() =>
        void save().then((ok) => {
          if (!ok) return;
          onChanged();
          onClose();
        })
      }
      footer={
        <>
          <Button variant="secondary" onClick={onClose}>
            Cancel
          </Button>
          <Button type="submit" busy={act.busy} icon={<Icon.ObjectLock />}>
            {b.object_lock ? "Save" : "Turn on"}
          </Button>
        </>
      }
    >
      <div className="stack">
        {act.error ? <Alert>{act.error}</Alert> : null}
        {b.object_lock ? null : <Alert tone="warning">Object lock and versioning cannot be turned off in this bucket afterwards.</Alert>}
        <Select
          label="Default retention"
          value={kind}
          onChange={setKind}
          options={[
            { value: "none", label: "None: clients lock single versions" },
            { value: "GOVERNANCE", label: "Governance: a special permission can bypass it" },
            { value: "COMPLIANCE", label: "Compliance: nobody can shorten it, not even root" },
          ]}
        />
        {kind === "none" ? null : (
          <div className="grid grid--pair">
            <Field label="Keep new versions for" type="number" min={1} max={unit === "years" ? 100 : 36500} required value={period} onChange={(e) => setPeriod(e.target.value)} />
            <Segmented label="Unit" value={unit} onChange={setUnit} options={[{ value: "days", label: "Days" }, { value: "years", label: "Years" }]} />
          </div>
        )}
      </div>
    </Modal>
  );
}

// ---- Lifecycle ---------------------------------------------------------------

const days = (n: number) => `${count(n)} ${n === 1 ? "day" : "days"}`;

function actions(r: LifecycleRule): string[] {
  const out: string[] = [];
  if (r.expire_days) out.push(`Expire after ${days(r.expire_days)}`);
  if (r.expire_date) out.push(`Expire on ${new Date(r.expire_date * 1000).toLocaleDateString(undefined, { timeZone: "UTC" })}`);
  if (r.expire_markers) out.push("Remove lone delete markers");
  if (r.noncurrent_days) out.push(`Delete old versions after ${days(r.noncurrent_days)}${r.noncurrent_keep ? `, keep the newest ${count(r.noncurrent_keep)}` : ""}`);
  if (r.abort_days) out.push(`Abort unfinished uploads after ${days(r.abort_days)}`);
  return out;
}

function scope(r: LifecycleRule): ReactNode {
  const sizes = [r.larger_than !== null ? `larger than ${bytes(r.larger_than)}` : "", r.smaller_than !== null ? `smaller than ${bytes(r.smaller_than)}` : ""].filter(Boolean).join(", ");
  return (
    <>
      {r.prefix ? <code className="mono">{r.prefix}</code> : "All objects"}
      {Object.entries(r.tags).map(([k, v]) => (
        <Tag key={k}>{`${k}=${v}`}</Tag>
      ))}
      {sizes ? <span className="muted small">{` ${sizes}`}</span> : null}
    </>
  );
}

export function Lifecycle({ bucket: b }: { bucket: BucketDetail }) {
  const { data, error, reload } = useData(() => buckets.lifecycle(b.name), [b.name]);
  // Index of the rule being edited; -1 is a new one.
  const [editing, setEditing] = useState<number | null>(null);
  const [removing, setRemoving] = useState<number | null>(null);
  const act = useAction();
  const edit = b.can.write_lifecycle;
  const save = (rules: LifecycleRule[]) =>
    act.run(async () => {
      await buckets.setLifecycle(b.name, rules);
      await reload();
    });
  return (
    <Loader data={data} error={error}>
      {(rules) => (
        <Card
          flush
          title="Lifecycle rules"
          icon={<Icon.Lifecycle />}
          actions={
            edit ? (
              <Button size="sm" icon={<Icon.Add />} onClick={() => setEditing(-1)}>
                Add rule
              </Button>
            ) : null
          }
        >
          {rules.length ? (
            <Table
              head={["Rule", "Applies to", "Action", "Status", ""]}
              rows={rules.map((r, i) => ({
                key: r.id,
                cells: [
                  r.id,
                  scope(r),
                  <div className="stack stack--sm">{actions(r).map((a) => <span key={a}>{a}</span>)}</div>,
                  <Badge tone={r.enabled ? "success" : "neutral"}>{r.enabled ? "Active" : "Off"}</Badge>,
                  edit ? (
                    <div className="row row--end">
                      <Button variant="ghost" size="sm" iconOnly label={`Edit ${r.id}`} icon={<Icon.Edit />} onClick={() => setEditing(i)} />
                      <Button variant="ghost" size="sm" iconOnly label={`Delete ${r.id}`} icon={<Icon.Delete />} onClick={() => setRemoving(i)} />
                    </div>
                  ) : null,
                ],
              }))}
            />
          ) : (
            <Empty icon={<Icon.Lifecycle />}>No rules. A rule can delete old objects, old versions and unfinished uploads by itself.</Empty>
          )}
          {editing !== null ? (
            <RuleDialog
              rule={rules[editing]}
              taken={rules.filter((_, i) => i !== editing).map((r) => r.id)}
              versioned={b.versioning !== "off"}
              busy={act.busy}
              error={act.error}
              onClose={() => {
                setEditing(null);
                act.setError(null);
              }}
              onSave={(r) => void save(editing < 0 ? [...rules, r] : rules.map((o, i) => (i === editing ? r : o))).then((ok) => ok && setEditing(null))}
            />
          ) : null}
          <ConfirmDialog
            open={removing !== null}
            title="Delete rule"
            actionLabel="Delete rule"
            busy={act.busy}
            error={act.error}
            onClose={() => {
              setRemoving(null);
              act.setError(null);
            }}
            onConfirm={() => void save(rules.filter((_, i) => i !== removing)).then((ok) => ok && setRemoving(null))}
          >
            Objects are no longer deleted by this rule. What it has deleted stays deleted.
          </ConfirmDialog>
        </Card>
      )}
    </Loader>
  );
}

const number = (s: string) => (s.trim() ? Number(s) : null);
const day = (unix: number | null) => (unix === null ? "" : new Date(unix * 1000).toISOString().slice(0, 10));

function RuleDialog({ rule, taken, versioned, busy, error, onClose, onSave }: { rule?: LifecycleRule; taken: string[]; versioned: boolean; busy: boolean; error: string | null; onClose: () => void; onSave: (r: LifecycleRule) => void }) {
  const [id, setId] = useState(rule?.id ?? "");
  const [enabled, setEnabled] = useState(rule?.enabled ?? true);
  const [prefix, setPrefix] = useState(rule?.prefix ?? "");
  const [larger, setLarger] = useState(rule?.larger_than?.toString() ?? "");
  const [smaller, setSmaller] = useState(rule?.smaller_than?.toString() ?? "");
  const [when, setWhen] = useState(rule?.expire_date ? "date" : rule?.expire_markers ? "markers" : rule && !rule.expire_days ? "never" : "days");
  const [expire, setExpire] = useState(rule?.expire_days?.toString() ?? "30");
  const [date, setDate] = useState(day(rule?.expire_date ?? null));
  const [old, setOld] = useState(rule?.noncurrent_days?.toString() ?? "");
  const [keep, setKeep] = useState(rule?.noncurrent_keep ? String(rule.noncurrent_keep) : "");
  const [abort, setAbort] = useState(rule?.abort_days?.toString() ?? "");
  const [tags, setTags] = useState(rule?.tags ?? {});
  const tagged = Object.keys(tags).length > 0;
  const clash = taken.includes(id.trim());
  const nothing = when === "never" && !old.trim() && !abort.trim();
  return (
    <Modal
      open
      wide
      title={rule ? "Edit rule" : "Add rule"}
      onClose={onClose}
      onSubmit={() =>
        onSave({
          id: id.trim(),
          enabled,
          prefix,
          larger_than: number(larger),
          smaller_than: number(smaller),
          expire_days: when === "days" ? number(expire) : null,
          expire_date: when === "date" ? Date.parse(`${date}T00:00:00Z`) / 1000 : null,
          expire_markers: when === "markers",
          noncurrent_days: number(old),
          noncurrent_keep: number(old) ? number(keep) : null,
          abort_days: number(abort),
          tags,
        })
      }
      footer={
        <>
          <Button variant="secondary" onClick={onClose}>
            Cancel
          </Button>
          <Button type="submit" busy={busy} disabled={!id.trim() || clash || nothing} icon={<Icon.Lifecycle />}>
            Save rule
          </Button>
        </>
      }
    >
      <div className="stack stack--lg">
        {error ? <Alert>{error}</Alert> : null}
        <div className="grid grid--pair">
          <Field label="Name" autoFocus required maxLength={255} value={id} onChange={(e) => setId(e.target.value)} hint={clash ? "Another rule has this name." : undefined} />
          <Field label="Only keys that begin with" className="mono" autoComplete="off" spellCheck={false} placeholder="logs/" value={prefix} onChange={(e) => setPrefix(e.target.value)} hint="Empty: all objects" />
        </div>
        <div className="grid grid--pair">
          <Select
            label="Expire objects"
            value={when}
            onChange={setWhen}
            options={[{ value: "days", label: "A number of days after they were written" }, { value: "date", label: "On a date" }, ...(versioned ? [{ value: "markers", label: "Only delete markers without versions" }] : []), { value: "never", label: "Never" }]}
            hint={versioned ? "Expired objects become old versions." : "Expired objects are deleted for good."}
          />
          {when === "days" ? <Field label="Days" type="number" min={1} max={36500} required value={expire} onChange={(e) => setExpire(e.target.value)} /> : null}
          {when === "date" ? <Field label="Date" type="date" required value={date} onChange={(e) => setDate(e.target.value)} hint="From midnight UTC" /> : null}
        </div>
        {versioned ? (
          <div className="grid grid--pair">
            <Field label="Delete old versions after (days)" type="number" min={1} max={36500} value={old} onChange={(e) => setOld(e.target.value)} hint="Counted from when they were replaced. Empty: never" />
            <Field label="But always keep the newest" type="number" min={0} disabled={!old.trim()} value={keep} onChange={(e) => setKeep(e.target.value)} hint="Number of old versions of each object" />
          </div>
        ) : null}
        <div className="grid grid--pair">
          <Field label="Only larger than (bytes)" type="number" min={0} disabled={!!abort.trim()} value={larger} onChange={(e) => setLarger(e.target.value)} />
          <Field label="Only smaller than (bytes)" type="number" min={1} disabled={!!abort.trim()} value={smaller} onChange={(e) => setSmaller(e.target.value)} />
        </div>
        <TagEditor label="Only objects with these tags" tags={tags} onChange={setTags} />
        <Field label="Abort unfinished uploads after (days)" type="number" min={1} max={36500} disabled={!!larger.trim() || !!smaller.trim() || tagged} value={abort} onChange={(e) => setAbort(e.target.value)} hint="Empty: never. Cannot be combined with object sizes or tags." />
        <Checkbox label="This rule is active" checked={enabled} onChange={setEnabled} />
      </div>
    </Modal>
  );
}

// ---- Deleted objects -----------------------------------------------------------

export function Deleted({ bucket: b, onChanged }: Props) {
  const first = useData(() => buckets.deleted(b.name), [b.name]);
  const [more, setMore] = useState<{ entries: DeletedObject[]; next: string | null } | null>(null);
  const act = useAction();
  const entries = [...(first.data?.entries ?? []), ...(more?.entries ?? [])];
  const next = more ? more.next : (first.data?.next ?? null);
  return (
    <Card flush>
      <Loader data={first.data} error={first.error}>
        {() => (
          <>
            {act.error ? <Alert>{act.error}</Alert> : null}
            {entries.length ? (
              <Table
                head={["Key", "Deleted", ""]}
                rows={entries.map((o) => ({
                  key: o.key,
                  cells: [
                    <code className="mono">{o.key}</code>,
                    <span title={dateTime(o.deleted_at)}>{relative(o.deleted_at)}</span>,
                    b.can.delete_versions ? (
                      <div className="row row--end">
                        <Button
                          variant="ghost"
                          size="sm"
                          icon={<Icon.Versioning />}
                          onClick={() =>
                            void act
                              .run(() => buckets.undelete(b.name, o.key, o.id))
                              .then(() => {
                                setMore(null);
                                void first.reload();
                                onChanged();
                              })
                          }
                        >
                          Restore
                        </Button>
                      </div>
                    ) : null,
                  ],
                }))}
              />
            ) : next ? null : (
              <Empty icon={<Icon.Versioning />}>No deleted objects. While versioning is on, objects that are deleted can be restored here.</Empty>
            )}
            {next ? (
              <div className="load-more">
                <Button
                  variant="secondary"
                  size="sm"
                  busy={act.busy}
                  onClick={() =>
                    void act.run(async () => {
                      const r = await buckets.deleted(b.name, next);
                      setMore({ entries: [...(more?.entries ?? []), ...r.entries], next: r.next });
                    })
                  }
                >
                  Load more
                </Button>
              </div>
            ) : null}
          </>
        )}
      </Loader>
    </Card>
  );
}

