// Pieces shared by the IAM pages.

import { useState } from "react";
import { iam, type AccessKey, type NewAccessKey, type SessionInfo } from "../../api";
import { dateTime, relative } from "../../format";
import { useCan } from "../../can";
import { useAction } from "../../hooks";
import { Icon } from "../../icons";
import { Alert, Badge, Button, ConfirmDialog, Empty, Field, Link, Modal, SecretReveal, Select, Table, TextArea } from "../../ui";

/** Picker that adds one item from `options` (excluding those already present). */
export function AddPicker({ label, options, present, onAdd, actionLabel }: { label: string; options: string[]; present: string[]; onAdd: (v: string) => Promise<boolean>; actionLabel: string }) {
  const [value, setValue] = useState("");
  const [busy, setBusy] = useState(false);
  const free = options.filter((o) => !present.includes(o));
  if (!free.length) return null;
  return (
    <div className="picker">
      <Select label={label} value={value} onChange={setValue} placeholder="Choose…" options={free.map((v) => ({ value: v }))} />
      <Button
        variant="secondary"
        icon={<Icon.Add />}
        busy={busy}
        disabled={!value}
        onClick={async () => {
          setBusy(true);
          if (await onAdd(value)) setValue("");
          setBusy(false);
        }}
      >
        {actionLabel}
      </Button>
    </div>
  );
}

export function KeyStatus({ k }: { k: AccessKey }) {
  if (k.expires_at && k.expires_at * 1000 < Date.now()) return <Badge tone="danger">Expired</Badge>;
  return k.status === "active" ? <Badge tone="success">Active</Badge> : <Badge tone="neutral">Inactive</Badge>;
}

const POLICY_HINT = `{
  "Version": "2012-10-17",
  "Statement": [
    {
      "Effect": "Allow",
      "Action": ["s3:GetObject", "s3:ListBucket"],
      "Resource": ["arn:noglobe:s3:::my-bucket", "arn:noglobe:s3:::my-bucket/*"]
    }
  ]
}`;

/** Create an access key or service account for `user`; reveals the secret once. */
export function CreateKeyModal({ user, open, onClose, onCreated }: { user: string; open: boolean; onClose: () => void; onCreated: () => void }) {
  const [description, setDescription] = useState("");
  const [expiry, setExpiry] = useState("never");
  const [kind, setKind] = useState("personal");
  const [policy, setPolicy] = useState(POLICY_HINT);
  const [created, setCreated] = useState<NewAccessKey | null>(null);
  const act = useAction();

  function close() {
    setCreated(null);
    setDescription("");
    setExpiry("never");
    setKind("personal");
    setPolicy(POLICY_HINT);
    act.setError(null);
    onClose();
  }

  async function submit() {
    await act.run(async () => {
      const k = await iam.createKey(user, {
        description: description.trim(),
        expires_in_days: expiry === "never" ? undefined : Number(expiry),
        policy: kind === "service" ? policy : undefined,
      });
      setCreated(k);
      onCreated();
    });
  }

  if (created)
    return (
      <Modal open={open} title="Access key created" onClose={close} footer={<Button onClick={close}>I have stored the secret</Button>}>
        <SecretReveal
          filename={`noglobe-${created.access_key_id}.json`}
          items={[
            ["Access key", created.access_key_id],
            ["Secret key", created.secret_key],
          ]}
        />
      </Modal>
    );

  return (
    <Modal
      open={open}
      wide={kind === "service"}
      title={`New access key for ${user}`}
      onClose={close}
      onSubmit={submit}
      footer={
        <>
          <Button variant="secondary" onClick={close}>
            Cancel
          </Button>
          <Button type="submit" busy={act.busy} icon={<Icon.AccessKeys />}>
            Create key
          </Button>
        </>
      }
    >
      <div className="stack">
        {act.error ? <Alert>{act.error}</Alert> : null}
        <Select
          label="Type"
          value={kind}
          onChange={setKind}
          options={[
            { value: "personal", label: "Personal key — same permissions as the user" },
            { value: "service", label: "Service account — restricted by its own policy" },
          ]}
        />
        <Field label="Description" value={description} maxLength={256} placeholder="e.g. nightly backup job" onChange={(e) => setDescription(e.target.value)} />
        <Select
          label="Expires"
          value={expiry}
          onChange={setExpiry}
          options={[
            { value: "never", label: "Never" },
            { value: "7", label: "In 7 days" },
            { value: "30", label: "In 30 days" },
            { value: "90", label: "In 90 days" },
            { value: "365", label: "In 1 year" },
          ]}
        />
        {kind === "service" ? (
          <TextArea label="Session policy" code rows={12} value={policy} onChange={setPolicy} hint="The key can do only what both this policy and the user's own policies allow." />
        ) : null}
      </div>
    </Modal>
  );
}

/** Access-key table with activate/deactivate and delete. */
export function KeyTable({ keys, onChanged, showOwner, readOnly }: { keys: AccessKey[]; onChanged: () => void; showOwner?: boolean; readOnly?: boolean }) {
  const can = useCan();
  const mayDelete = (k: AccessKey) => !readOnly && can(k.service_account ? "iam:DeleteServiceAccount" : "iam:DeleteAccessKey");
  const [deleting, setDeleting] = useState<AccessKey | null>(null);
  const act = useAction();
  if (!keys.length) return <Empty icon={<Icon.AccessKeys />}>No access keys yet.</Empty>;
  return (
    <>
      {act.error && !deleting ? <Alert>{act.error}</Alert> : null}
      <Table
        head={["Access key", ...(showOwner ? ["Owner"] : []), "Description", "Type", "Status", "Created", "Expires", ""]}
        rows={keys.map((k) => ({
          key: k.access_key_id,
          cells: [
            <code className="mono">{k.access_key_id}</code>,
            ...(showOwner ? [<Link to={`/iam/users/${encodeURIComponent(k.owner)}`}>{k.owner}</Link>] : []),
            k.description || <span className="muted">—</span>,
            k.service_account ? <Badge tone="info">Service account</Badge> : <Badge tone="neutral">Personal</Badge>,
            <KeyStatus k={k} />,
            <span title={dateTime(k.created_at)}>{relative(k.created_at)}</span>,
            k.expires_at ? <span title={dateTime(k.expires_at)}>{relative(k.expires_at)}</span> : <span className="muted">Never</span>,
            <div className="row row--end">
              {!readOnly && can("iam:UpdateAccessKey") ? (
              <Button
                variant="ghost"
                size="sm"
                icon={k.status === "active" ? <Icon.Lock /> : <Icon.Unlock />}
                onClick={() => void act.run(() => iam.setKeyStatus(k.access_key_id, k.status === "active" ? "inactive" : "active")).then((ok) => ok && onChanged())}
              >
                {k.status === "active" ? "Deactivate" : "Activate"}
              </Button>
              ) : null}
              {mayDelete(k) ? <Button variant="ghost" size="sm" iconOnly label={`Delete ${k.access_key_id}`} icon={<Icon.Delete />} onClick={() => setDeleting(k)} /> : null}
            </div>,
          ],
        }))}
      />
      <ConfirmDialog
        open={deleting !== null}
        title="Delete access key"
        actionLabel="Delete key"
        busy={act.busy}
        error={act.error}
        onClose={() => {
          setDeleting(null);
          act.setError(null);
        }}
        onConfirm={() =>
          void act.run(() => iam.deleteKey(deleting!.access_key_id)).then((ok) => {
            if (ok) {
              setDeleting(null);
              onChanged();
            }
          })
        }
      >
        Applications using <code className="mono">{deleting?.access_key_id}</code> will stop working immediately. This cannot be undone.
      </ConfirmDialog>
    </>
  );
}

function agent(ua: string | null): string {
  if (!ua) return "Unknown client";
  const browser = /Edg\//.test(ua) ? "Edge" : /Chrome\//.test(ua) ? "Chrome" : /Firefox\//.test(ua) ? "Firefox" : /Safari\//.test(ua) ? "Safari" : /curl\//.test(ua) ? "curl" : "Browser";
  const os = /Mac OS X/.test(ua) ? "macOS" : /Windows/.test(ua) ? "Windows" : /Android/.test(ua) ? "Android" : /iPhone|iPad/.test(ua) ? "iOS" : /Linux/.test(ua) ? "Linux" : "";
  return os ? `${browser} on ${os}` : browser;
}

/** `own`: ending one's own sessions needs no permission. */
export function SessionTable({ sessions, onChanged, own, readOnly }: { sessions: SessionInfo[]; onChanged: () => void; own?: boolean; readOnly?: boolean }) {
  const can = useCan();
  const mayEnd = own || (!readOnly && can("iam:UpdateUser"));
  const act = useAction();
  const owners = sessions.some((s) => s.user !== undefined);
  if (!sessions.length) return <Empty icon={<Icon.Sessions />}>No active sessions.</Empty>;
  return (
    <>
      {act.error ? <Alert>{act.error}</Alert> : null}
      <Table
        head={[...(owners ? ["User"] : []), "Client", "IP address", "Signed in", "Last active", "MFA", ""]}
        rows={sessions.map((s) => ({
          key: s.id,
          cells: [
            ...(owners ? [<Link to={`/iam/users/${encodeURIComponent(s.user ?? "")}`} strong>{s.user}</Link>] : []),
            <div className="row">
              <span title={s.user_agent ?? undefined}>{agent(s.user_agent)}</span>
              {s.current ? <Badge tone="info">This session</Badge> : null}
            </div>,
            <code className="mono">{s.source_ip ?? "—"}</code>,
            <span title={dateTime(s.created_at)}>{relative(s.created_at)}</span>,
            <span title={dateTime(s.last_seen)}>{relative(s.last_seen)}</span>,
            s.mfa ? <Badge tone="success">Verified</Badge> : <Badge tone="neutral">No</Badge>,
            s.current || !mayEnd ? null : (
              <div className="row row--end">
                <Button variant="ghost" size="sm" icon={<Icon.SignOut />} onClick={() => void act.run(() => iam.revokeSession(s.id)).then((ok) => ok && onChanged())}>
                  Revoke
                </Button>
              </div>
            ),
          ],
        }))}
      />
    </>
  );
}
