// Gives an application its own access key for one bucket, and the code to begin
// with. Keys made here can do nothing outside of the bucket.

import { useMemo, useState } from "react";
import { buckets, iam, type BucketDetail, type NewAccessKey } from "../api";
import { useAction, useData } from "../hooks";
import { Icon } from "../icons";
import { SNIPPETS } from "../snippets";
import { Alert, Button, Checkbox, CopyButton, Field, Link, Modal, SecretReveal, Select } from "../ui";

const RIGHTS = [
  { id: "store", label: "Store files", actions: ["s3:PutObject", "s3:AbortMultipartUpload"] },
  { id: "read", label: "Read files and create links to them", actions: ["s3:GetObject"] },
  { id: "list", label: "List all files", actions: ["s3:ListBucket"] },
  { id: "delete", label: "Delete files", actions: ["s3:DeleteObject"] },
] as const;
type Right = (typeof RIGHTS)[number]["id"];

function policy(bucket: string, rights: Right[]): string {
  const actions = RIGHTS.filter((r) => rights.includes(r.id)).flatMap((r) => [...r.actions]);
  const of = (list: string[], resource: string) => (list.length ? [{ Effect: "Allow", Action: list, Resource: resource }] : []);
  return JSON.stringify(
    {
      Version: "2012-10-17",
      Statement: [
        ...of(actions.filter((a) => a !== "s3:ListBucket"), `arn:aws:s3:::${bucket}/*`),
        ...of(actions.filter((a) => a === "s3:ListBucket"), `arn:aws:s3:::${bucket}`),
      ],
    },
    null,
    2,
  );
}

function Snippets({ endpoint, bucket, region }: { endpoint: string; bucket: string; region: string }) {
  const [language, setLanguage] = useState(() => localStorage.getItem("noglobe-language") ?? "java");
  const s = SNIPPETS.find((x) => x.id === language) ?? SNIPPETS[0]!;
  const fill = (t: string) => t.replaceAll("{endpoint}", endpoint).replaceAll("{bucket}", bucket).replaceAll("{region}", region);
  return (
    <section className="stack stack--sm">
      <div className="form-row">
        <Select
          label="Example in"
          value={s.id}
          onChange={(v) => {
            localStorage.setItem("noglobe-language", v);
            setLanguage(v);
          }}
          options={SNIPPETS.map((x) => ({ value: x.id, label: x.label }))}
        />
        <CopyButton value={fill(s.code)} label="Copy the example" text="Copy code" />
      </div>
      <pre className="code-sample" tabIndex={0}>{fill(s.code)}</pre>
      <p className="muted small">
        Install: <code>{s.install}</code>
      </p>
    </section>
  );
}

export function ConnectDialog({ bucket, user, onClose }: { bucket: BucketDetail; user: string; onClose: () => void }) {
  const [name, setName] = useState("");
  const [rights, setRights] = useState<Right[]>(["store", "read"]);
  const [expiry, setExpiry] = useState("never");
  const [created, setCreated] = useState<NewAccessKey | null>(null);
  const shared = useData(() => (bucket.sharing ? buckets.sharing(bucket.name) : Promise.resolve(null)), [bucket.name]);
  const act = useAction();
  const endpoint = useMemo(() => (shared.data?.base ?? window.location.origin).replace(/\/+$/, ""), [shared.data]);

  if (created)
    return (
      <Modal open wide title={`${created.description} is ready`} onClose={onClose} footer={<Button onClick={onClose}>I have stored the secret</Button>}>
        <div className="stack stack--lg">
          <SecretReveal
            filename={`noglobe-${created.access_key_id}.json`}
            items={[
              ["Endpoint", endpoint],
              ["Region", bucket.region],
              ["Bucket", bucket.name],
              ["Access key", created.access_key_id],
              ["Secret key", created.secret_key],
            ]}
          />
          <Snippets endpoint={endpoint} bucket={bucket.name} region={bucket.region} />
        </div>
      </Modal>
    );

  return (
    <Modal
      open
      title={`Connect an application to ${bucket.name}`}
      onClose={onClose}
      onSubmit={() =>
        void act.run(async () =>
          setCreated(
            await iam.createKey(user, {
              description: name.trim(),
              expires_in_days: expiry === "never" ? undefined : Number(expiry),
              policy: policy(bucket.name, rights),
            }),
          ),
        )
      }
      footer={
        <>
          <Button variant="secondary" onClick={onClose}>
            Cancel
          </Button>
          <Button type="submit" busy={act.busy} disabled={!name.trim() || !rights.length} icon={<Icon.AccessKeys />}>
            Create key
          </Button>
        </>
      }
    >
      <div className="stack">
        {act.error ? <Alert>{act.error}</Alert> : null}
        <p className="muted small">The application gets an access key of its own. It works for this bucket only, and you can disable it at any time.</p>
        <Field label="Name of the application" autoFocus required maxLength={256} value={name} placeholder="e.g. statement mailer" onChange={(e) => setName(e.target.value)} />
        <div className="stack stack--sm" role="group" aria-label="It may">
          <span className="field__label">It may</span>
          {RIGHTS.map((r) => (
            <Checkbox key={r.id} label={r.label} checked={rights.includes(r.id)} onChange={(on) => setRights((l) => (on ? [...l, r.id] : l.filter((x) => x !== r.id)))} />
          ))}
        </div>
        <Select
          label="The key works"
          value={expiry}
          onChange={setExpiry}
          options={[
            { value: "never", label: "Until it is disabled" },
            { value: "90", label: "For 90 days" },
            { value: "365", label: "For 1 year" },
          ]}
          hint="Links to files end together with the key that made them."
        />
        <p className="muted small">
          Existing keys are under <Link to="/access-keys">My access keys</Link>.
        </p>
      </div>
    </Modal>
  );
}
