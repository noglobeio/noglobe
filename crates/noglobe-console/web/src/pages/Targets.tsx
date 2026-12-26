// Receivers for notifications and replication. Only administrators define
// them; bucket owners choose one by name.

import { useState } from "react";
import { targets, type Target, type TargetInput } from "../api";
import { count } from "../format";
import { useAction, useData } from "../hooks";
import { Icon } from "../icons";
import { Alert, Button, Card, Checkbox, ConfirmDialog, Empty, Field, Loader, Modal, Segmented, Table, Tag, TextArea, Toolbar } from "../ui";

const KIND = { webhook: "Web hook", s3: "S3 server" } as const;

export function Targets() {
  const { data, error, reload } = useData(() => targets.list(), []);
  // `null` in `target` is a new one.
  const [editing, setEditing] = useState<{ target: Target | null } | null>(null);
  const [removing, setRemoving] = useState<Target | null>(null);
  const [tests, setTests] = useState<Record<string, { ok: boolean; message: string } | "running">>({});
  const act = useAction();
  const test = async (name: string) => {
    setTests((t) => ({ ...t, [name]: "running" }));
    const r = await targets.test(name).catch((e: unknown) => ({ ok: false, message: e instanceof Error ? e.message : String(e) }));
    setTests((t) => ({ ...t, [name]: r }));
  };
  const failed = Object.entries(tests).flatMap(([name, t]) => (t !== "running" && !t.ok ? [{ name, message: t.message }] : []));
  return (
    <div className="stack stack--lg">
      <Toolbar>
        <p className="muted small">Buckets can report changes to a web hook, or copy their objects to a bucket on another S3 server.</p>
        {error ? null : (
          <Button icon={<Icon.Add />} onClick={() => setEditing({ target: null })}>
            Add target
          </Button>
        )}
      </Toolbar>
      {failed.map((f) => (
        <Alert key={f.name}>
          <strong>{f.name}</strong> does not work: {f.message}
        </Alert>
      ))}
      <Card flush>
        <Loader data={data} error={error}>
          {(all) =>
            all.length ? (
              <Table
                head={["Target", "Address", "Used by", ""]}
                rows={all.map((t) => {
                  const state = tests[t.name];
                  return {
                    key: t.name,
                    cells: [
                      <div className="row">
                        <strong>{t.name}</strong>
                        <Tag>{KIND[t.kind]}</Tag>
                      </div>,
                      <code className="mono">{t.url}</code>,
                      t.buckets.length ? (t.buckets.length > 2 ? `${count(t.buckets.length)} buckets` : t.buckets.join(", ")) : <span className="muted">No bucket</span>,
                      <div className="row row--end">
                        <Button variant="secondary" size="sm" busy={state === "running"} icon={state && state !== "running" && state.ok ? <Icon.Success /> : undefined} onClick={() => void test(t.name)}>
                          {state && state !== "running" && state.ok ? "Works" : "Test"}
                        </Button>
                        <Button variant="ghost" size="sm" iconOnly label={`Edit ${t.name}`} icon={<Icon.Edit />} onClick={() => setEditing({ target: t })} />
                        <Button variant="ghost" size="sm" iconOnly label={`Delete ${t.name}`} icon={<Icon.Delete />} disabled={t.buckets.length > 0} onClick={() => setRemoving(t)} />
                      </div>,
                    ],
                  };
                })}
              />
            ) : (
              <Empty icon={<Icon.Replication />}>No targets yet.</Empty>
            )
          }
        </Loader>
      </Card>
      {editing ? (
        <TargetDialog
          old={editing.target}
          onClose={() => setEditing(null)}
          onSaved={(name) => {
            setEditing(null);
            void reload();
            void test(name);
          }}
        />
      ) : null}
      <ConfirmDialog
        open={removing !== null}
        title="Delete target"
        actionLabel="Delete target"
        busy={act.busy}
        error={act.error}
        onClose={() => {
          setRemoving(null);
          act.setError(null);
        }}
        onConfirm={() =>
          void act
            .run(() => targets.remove(removing!.name))
            .then((ok) => {
              if (!ok) return;
              setRemoving(null);
              void reload();
            })
        }
      >
        Its address and credentials are forgotten.
      </ConfirmDialog>
    </div>
  );
}

function TargetDialog({ old, onClose, onSaved }: { old: Target | null; onClose: () => void; onSaved: (name: string) => void }) {
  const [name, setName] = useState(old?.name ?? "");
  const [kind, setKind] = useState<Target["kind"]>(old?.kind ?? "webhook");
  const [url, setUrl] = useState(old?.url ?? "");
  const [region, setRegion] = useState(old?.region || "us-east-1");
  const [key, setKey] = useState(old?.access_key ?? "");
  const [secret, setSecret] = useState("");
  const [ownCa, setOwnCa] = useState(!!old?.ca);
  const [ca, setCa] = useState(old?.ca ?? "");
  const act = useAction();
  const s3 = kind === "s3";
  const keep = old?.has_secret ? "Empty: keep the current one" : undefined;
  const save = () => {
    const b: TargetInput = { kind, url: url.trim(), ca: ownCa ? ca : "", ...(s3 ? { region: region.trim(), access_key: key.trim() } : {}), ...(secret ? { secret } : {}) };
    return act.run(() => (old ? targets.update(old.name, b) : targets.create({ ...b, name: name.trim() })));
  };
  return (
    <Modal
      open
      title={old ? `Edit ${old.name}` : "Add target"}
      onClose={onClose}
      onSubmit={() => void save().then((ok) => ok && onSaved(old?.name ?? name.trim()))}
      footer={
        <>
          <Button variant="secondary" onClick={onClose}>
            Cancel
          </Button>
          <Button type="submit" busy={act.busy} icon={<Icon.Replication />}>
            Save and test
          </Button>
        </>
      }
    >
      <div className="stack stack--lg">
        {act.error ? <Alert>{act.error}</Alert> : null}
        {old ? null : (
          <>
            <Segmented label="Kind" value={kind} onChange={(v) => setKind(v as Target["kind"])} options={[{ value: "webhook", label: "Web hook" }, { value: "s3", label: "S3 server" }]} />
            <Field label="Name" autoFocus required maxLength={64} pattern="[a-z0-9\-]+" value={name} onChange={(e) => setName(e.target.value)} hint="Lower-case letters, digits and hyphens. Cannot be changed." />
          </>
        )}
        <Field label="Address" type="url" className="mono" required spellCheck={false} placeholder={s3 ? "https://storage.example.com" : "https://example.com/hooks/storage"} value={url} onChange={(e) => setUrl(e.target.value)} hint={s3 ? "Of the server, without a bucket" : "Receives a POST request with JSON in the format of Amazon S3"} />
        {s3 ? (
          <div className="grid grid--pair">
            <Field label="Access key" className="mono" required autoComplete="off" spellCheck={false} value={key} onChange={(e) => setKey(e.target.value)} />
            <Field label="Region" className="mono" required spellCheck={false} value={region} onChange={(e) => setRegion(e.target.value)} />
          </div>
        ) : null}
        <Field label={s3 ? "Secret key" : "Signing secret"} type="password" autoComplete="new-password" required={s3 && !old} value={secret} onChange={(e) => setSecret(e.target.value)} hint={keep ?? (s3 ? undefined : "Optional. Requests are signed with it, so that the receiver can check where they come from.")} />
        <Checkbox label="The server has a certificate of a private authority" checked={ownCa} onChange={setOwnCa} />
        {ownCa ? <TextArea label="Certificate of the authority (PEM)" code rows={6} value={ca} onChange={setCa} /> : null}
      </div>
    </Modal>
  );
}
