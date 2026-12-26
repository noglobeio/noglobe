// What a bucket sends elsewhere: notifications and replication.

import { useEffect, useState, type ReactNode } from "react";
import { buckets, type BucketDetail, type NotificationRule, type Queue, type ReplicationRule } from "../api";
import { count, relative } from "../format";
import { useAction, useData } from "../hooks";
import { Icon } from "../icons";
import { Alert, Badge, Button, Card, Checkbox, ConfirmDialog, Empty, Field, Loader, Modal, Select, Table } from "../ui";

type Props = { bucket: BucketDetail };

const EVENTS = [
  { value: "s3:ObjectCreated:*", label: "Objects are written" },
  { value: "s3:ObjectRemoved:*", label: "Objects are deleted" },
  { value: "s3:LifecycleExpiration:*", label: "A lifecycle rule deletes objects" },
  { value: "s3:ObjectTagging:*", label: "Tags of objects are changed" },
];

const eventLabel = (e: string) => EVENTS.find((x) => x.value === e)?.label ?? e;

function QueueState({ q }: { q: Queue }) {
  const n = `${count(q.waiting)} waiting`;
  return (
    <div className="stack stack--sm">
      {q.error ? (
        <>
          <Badge tone="danger">{`Failing, ${n}`}</Badge>
          <span className="muted small">{`${q.error}${q.since ? ` (${relative(q.since)})` : ""}`}</span>
        </>
      ) : q.syncing ? (
        <Badge tone="info">{`Copying existing objects, ${n}`}</Badge>
      ) : (
        <Badge tone={q.waiting ? "info" : "success"}>{q.waiting ? n : "Up to date"}</Badge>
      )}
      {q.lost ? <span className="muted small">{`${count(q.lost)} events were lost because too many were waiting`}</span> : null}
    </div>
  );
}

const Filter = ({ prefix, suffix }: { prefix: string; suffix?: string }) =>
  prefix || suffix ? (
    <code className="mono">
      {prefix}*{suffix}
    </code>
  ) : (
    <>All objects</>
  );

/** The parts both lists have in common. */
function Rules<T extends { id: string }>({ title, icon, empty, noTargets, head, data, error, edit, cells, save, reload, dialog, extra }: {
  title: string;
  icon: ReactNode;
  empty: string;
  noTargets: string;
  head: string[];
  data: { rules: T[]; targets: string[] } | null;
  error: string | null;
  edit: boolean;
  cells: (r: T) => ReactNode[];
  save: (rules: T[]) => Promise<unknown>;
  reload: () => Promise<void>;
  dialog: (p: { rule: T | undefined; targets: string[]; taken: string[]; busy: boolean; error: string | null; onClose: () => void; onSave: (r: T) => void }) => ReactNode;
  extra?: (r: T) => ReactNode;
}) {
  // Index of the rule being edited; -1 is a new one.
  const [editing, setEditing] = useState<number | null>(null);
  const [removing, setRemoving] = useState<number | null>(null);
  const act = useAction();
  useEffect(() => {
    const t = setInterval(() => void reload(), 5000);
    return () => clearInterval(t);
  }, [reload]);
  const store = (rules: T[]) =>
    act.run(async () => {
      await save(rules);
      await reload();
    });
  return (
    <Card
      flush
      title={title}
      icon={icon}
      actions={
        edit && data?.targets.length ? (
          <Button size="sm" icon={<Icon.Add />} onClick={() => setEditing(-1)}>
            Add rule
          </Button>
        ) : null
      }
    >
      <Loader data={data} error={error}>
        {({ rules, targets }) => (
          <>
            {rules.length ? (
              <Table
                head={[...head, ""]}
                rows={rules.map((r, i) => ({
                  key: r.id,
                  cells: [
                    ...cells(r),
                    edit ? (
                      <div className="row row--end">
                        {extra?.(r)}
                        <Button variant="ghost" size="sm" iconOnly label={`Edit ${r.id}`} icon={<Icon.Edit />} onClick={() => setEditing(i)} />
                        <Button variant="ghost" size="sm" iconOnly label={`Delete ${r.id}`} icon={<Icon.Delete />} onClick={() => setRemoving(i)} />
                      </div>
                    ) : null,
                  ],
                }))}
              />
            ) : (
              <Empty icon={icon}>{targets.length ? empty : noTargets}</Empty>
            )}
            {editing !== null
              ? dialog({
                  rule: rules[editing],
                  targets,
                  taken: rules.filter((_, i) => i !== editing).map((r) => r.id),
                  busy: act.busy,
                  error: act.error,
                  onClose: () => {
                    setEditing(null);
                    act.setError(null);
                  },
                  onSave: (r) => void store(editing < 0 ? [...rules, r] : rules.map((o, i) => (i === editing ? r : o))).then((ok) => ok && setEditing(null)),
                })
              : null}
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
              onConfirm={() => void store(rules.filter((_, i) => i !== removing)).then((ok) => ok && setRemoving(null))}
            >
              What is still waiting to be sent by this rule is dropped. What has arrived stays there.
            </ConfirmDialog>
          </>
        )}
      </Loader>
    </Card>
  );
}

const TARGETS_HINT = "An administrator has to add a target first, on the page Targets.";

export function Forwarding({ bucket: b }: Props) {
  return (
    <div className="stack stack--lg">
      {b.can.read_replication ? <Replication bucket={b} /> : null}
      {b.can.read_notifications ? <Notifications bucket={b} /> : null}
    </div>
  );
}

function Replication({ bucket: b }: Props) {
  const { data, error, reload } = useData(() => buckets.replication(b.name), [b.name]);
  const act = useAction();
  return (
    <>
      {act.error ? <Alert>{act.error}</Alert> : null}
      <Rules<ReplicationRule>
        title="Replication"
        icon={<Icon.Replication />}
        empty="No rules. A rule copies every change to a bucket on another server, for example in another building."
        noTargets={`No S3 server to copy to. ${TARGETS_HINT}`}
        head={["Rule", "Applies to", "Copies to", "State"]}
        data={data}
        error={error}
        reload={reload}
        edit={b.can.write_replication}
        save={(rules) => buckets.setReplication(b.name, rules)}
        cells={(r) => [
          r.id,
          <Filter prefix={r.prefix} />,
          <span>
            <strong>{r.target}</strong> <code className="mono">{r.bucket}</code>
          </span>,
          r.enabled && r.queue ? <QueueState q={r.queue} /> : <Badge tone="neutral">Off</Badge>,
        ]}
        extra={(r) =>
          r.enabled ? (
            <Button variant="ghost" size="sm" busy={act.busy} disabled={r.queue?.syncing} onClick={() => void act.run(() => buckets.syncReplication(b.name, r.id)).then(() => reload())}>
              Copy all again
            </Button>
          ) : null
        }
        dialog={(p) => <ReplicationDialog {...p} source={b.name} />}
      />
    </>
  );
}

type DialogProps<T> = { rule: T | undefined; targets: string[]; taken: string[]; busy: boolean; error: string | null; onClose: () => void; onSave: (r: T) => void };

function RuleModal({ title, icon, busy, valid, error, onClose, onSubmit, children }: { title: string; icon: ReactNode; busy: boolean; valid: boolean; error: string | null; onClose: () => void; onSubmit: () => void; children: ReactNode }) {
  return (
    <Modal
      open
      wide
      title={title}
      onClose={onClose}
      onSubmit={onSubmit}
      footer={
        <>
          <Button variant="secondary" onClick={onClose}>
            Cancel
          </Button>
          <Button type="submit" busy={busy} disabled={!valid} icon={icon}>
            Save rule
          </Button>
        </>
      }
    >
      <div className="stack stack--lg">
        {error ? <Alert>{error}</Alert> : null}
        {children}
      </div>
    </Modal>
  );
}

function ReplicationDialog({ rule, targets, taken, source, busy, error, onClose, onSave }: DialogProps<ReplicationRule> & { source: string }) {
  const [id, setId] = useState(rule?.id ?? "");
  const [enabled, setEnabled] = useState(rule?.enabled ?? true);
  const [target, setTarget] = useState(rule?.target ?? targets[0] ?? "");
  const [bucket, setBucket] = useState(rule?.bucket ?? source);
  const [prefix, setPrefix] = useState(rule?.prefix ?? "");
  const [deletes, setDeletes] = useState(rule?.deletes ?? true);
  const [existing, setExisting] = useState(rule?.existing ?? true);
  const clash = taken.includes(id.trim());
  return (
    <RuleModal title={rule ? "Edit replication rule" : "Add replication rule"} icon={<Icon.Replication />} busy={busy} valid={!!id.trim() && !clash && !!target} error={error} onClose={onClose} onSubmit={() => onSave({ id: id.trim(), enabled, target, bucket: bucket.trim(), prefix, deletes, existing })}>
      <div className="grid grid--pair">
        <Field label="Name" autoFocus required maxLength={255} value={id} onChange={(e) => setId(e.target.value)} hint={clash ? "Another rule has this name." : undefined} />
        <Field label="Only keys that begin with" className="mono" autoComplete="off" spellCheck={false} placeholder="photos/" value={prefix} onChange={(e) => setPrefix(e.target.value)} hint="Empty: all objects" />
      </div>
      <div className="grid grid--pair">
        <Select label="Server" value={target} onChange={setTarget} options={targets.map((t) => ({ value: t }))} />
        <Field label="Bucket there" className="mono" required spellCheck={false} value={bucket} onChange={(e) => setBucket(e.target.value)} hint="Must exist. Use versioning on both sides." />
      </div>
      <Checkbox label="Copy the objects that exist already" checked={existing} onChange={setExisting} />
      <Checkbox label="Also delete there what is deleted here" checked={deletes} onChange={setDeletes} />
      <Checkbox label="This rule is active" checked={enabled} onChange={setEnabled} />
    </RuleModal>
  );
}

function Notifications({ bucket: b }: Props) {
  const { data, error, reload } = useData(() => buckets.notifications(b.name), [b.name]);
  return (
    <Rules<NotificationRule>
      title="Notifications"
      icon={<Icon.Notifications />}
      empty="No rules. A rule tells a web hook about changes, so that other software can react at once."
      noTargets={`No web hook to notify. ${TARGETS_HINT}`}
      head={["Rule", "Applies to", "When", "Web hook", "State"]}
      data={data}
      error={error}
      reload={reload}
      edit={b.can.write_notifications}
      save={(rules) => buckets.setNotifications(b.name, rules)}
      cells={(r) => [
        r.id,
        <Filter prefix={r.prefix} suffix={r.suffix} />,
        <div className="stack stack--sm">{r.events.map((e) => <span key={e}>{eventLabel(e)}</span>)}</div>,
        <strong>{r.target}</strong>,
        r.queue ? <QueueState q={r.queue} /> : null,
      ]}
      dialog={(p) => <NotificationDialog {...p} />}
    />
  );
}

function NotificationDialog({ rule, targets, taken, busy, error, onClose, onSave }: DialogProps<NotificationRule>) {
  const [id, setId] = useState(rule?.id ?? "");
  const [target, setTarget] = useState(rule?.target ?? targets[0] ?? "");
  const [events, setEvents] = useState(rule?.events ?? [EVENTS[0]!.value]);
  const [prefix, setPrefix] = useState(rule?.prefix ?? "");
  const [suffix, setSuffix] = useState(rule?.suffix ?? "");
  const clash = taken.includes(id.trim());
  // Finer events set by an S3 client stay in the list and can be kept.
  const choices = [...EVENTS, ...(rule?.events ?? []).filter((e) => !EVENTS.some((x) => x.value === e)).map((e) => ({ value: e, label: e }))];
  return (
    <RuleModal title={rule ? "Edit notification rule" : "Add notification rule"} icon={<Icon.Notifications />} busy={busy} valid={!!id.trim() && !clash && !!target && events.length > 0} error={error} onClose={onClose} onSubmit={() => onSave({ id: id.trim(), target, events, prefix, suffix })}>
      <div className="grid grid--pair">
        <Field label="Name" autoFocus required maxLength={255} value={id} onChange={(e) => setId(e.target.value)} hint={clash ? "Another rule has this name." : undefined} />
        <Select label="Web hook" value={target} onChange={setTarget} options={targets.map((t) => ({ value: t }))} />
      </div>
      <div className="stack stack--sm" role="group" aria-label="Notify when">
        <h3 className="subhead">Notify when</h3>
        {choices.map((c) => (
          <Checkbox key={c.value} label={c.label} checked={events.includes(c.value)} onChange={(on) => setEvents(on ? [...events, c.value] : events.filter((e) => e !== c.value))} />
        ))}
      </div>
      <div className="grid grid--pair">
        <Field label="Only keys that begin with" className="mono" autoComplete="off" spellCheck={false} placeholder="incoming/" value={prefix} onChange={(e) => setPrefix(e.target.value)} />
        <Field label="Only keys that end with" className="mono" autoComplete="off" spellCheck={false} placeholder=".jpg" value={suffix} onChange={(e) => setSuffix(e.target.value)} />
      </div>
    </RuleModal>
  );
}
