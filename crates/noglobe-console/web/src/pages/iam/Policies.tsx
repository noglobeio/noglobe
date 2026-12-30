import { useEffect, useMemo, useState } from "react";
import { iam, type PolicyCheck, type PolicyDetail } from "../../api";
import { dateTime, plural, prettyJson, relative } from "../../format";
import { useCan } from "../../can";
import { useAction, useData } from "../../hooks";
import { Icon } from "../../icons";
import { navigate } from "../../router";
import { Alert, Badge, Breadcrumbs, Button, Card, Chip, ChipList, ConfirmDialog, EntityHeader, Field, Link, Loader, SearchField, Segmented, Select, Table, TextArea, Toolbar } from "../../ui";
import { PolicyBuilder } from "./PolicyBuilder";

export function Policies() {
  const { data, error } = useData(() => iam.policies(), []);
  const [q, setQ] = useState("");
  const can = useCan();
  const shown = useMemo(() => (data ?? []).filter((p) => p.name.toLowerCase().includes(q.trim().toLowerCase())), [data, q]);
  return (
    <div className="stack stack--lg">
      <Toolbar>
        <SearchField value={q} onChange={setQ} placeholder="Search policies" />
        {!error && can("iam:CreatePolicy") ? (
          <Button icon={<Icon.Add />} onClick={() => navigate("/iam/new-policy")}>
            Create policy
          </Button>
        ) : null}
      </Toolbar>
      <Card flush>
        <Loader data={data} error={error}>
          {() => (
            <Table
              head={["Policy", "Type", "Attached to", "Versions", "Updated"]}
              rows={shown.map((p) => ({
                key: p.name,
                cells: [
                  <div className="row">
                    <Icon.Policies className="row__icon" />
                    <Link to={`/iam/policies/${encodeURIComponent(p.name)}`} strong>
                      {p.name}
                    </Link>
                  </div>,
                  p.builtin ? <Badge tone="info">Built-in</Badge> : <Badge tone="neutral">Custom</Badge>,
                  p.attached_users + p.attached_groups ? `${plural(p.attached_users, "user")}, ${plural(p.attached_groups, "group")}` : <span className="muted">Not attached</span>,
                  String(p.versions),
                  p.updated_at ? <span title={dateTime(p.updated_at)}>{relative(p.updated_at)}</span> : "—",
                ],
              }))}
            />
          )}
        </Loader>
      </Card>
    </div>
  );
}

const TEMPLATES: Record<string, { label: string; doc: object }> = {
  "bucket-read": {
    label: "Read one bucket",
    doc: { Version: "2012-10-17", Statement: [{ Sid: "Read", Effect: "Allow", Action: ["s3:GetObject", "s3:ListBucket"], Resource: ["arn:noglobe:s3:::my-bucket", "arn:noglobe:s3:::my-bucket/*"] }] },
  },
  "bucket-rw": {
    label: "Read and write one bucket",
    doc: {
      Version: "2012-10-17",
      Statement: [{ Sid: "ReadWrite", Effect: "Allow", Action: ["s3:GetObject", "s3:PutObject", "s3:DeleteObject", "s3:ListBucket"], Resource: ["arn:noglobe:s3:::my-bucket", "arn:noglobe:s3:::my-bucket/*"] }],
    },
  },
  "prefix-home": {
    label: "Per-user home folder",
    doc: {
      Version: "2012-10-17",
      Statement: [
        { Sid: "ListHome", Effect: "Allow", Action: "s3:ListBucket", Resource: "arn:noglobe:s3:::home", Condition: { StringLike: { "s3:prefix": ["${aws:username}/*"] } } },
        { Sid: "UseHome", Effect: "Allow", Action: ["s3:GetObject", "s3:PutObject", "s3:DeleteObject"], Resource: "arn:noglobe:s3:::home/${aws:username}/*" },
      ],
    },
  },
  "deny-delete": {
    label: "Deny deletes everywhere",
    doc: { Version: "2012-10-17", Statement: [{ Sid: "NoDelete", Effect: "Deny", Action: ["s3:DeleteObject", "s3:DeleteBucket"], Resource: "*" }] },
  },
};

/** Debounced server-side validation of a policy document. */
function useValidation(doc: string, enabled: boolean): PolicyCheck | "checking" | null {
  const [state, setState] = useState<PolicyCheck | "checking" | null>(null);
  useEffect(() => {
    if (!enabled) return;
    setState("checking");
    let live = true;
    const t = setTimeout(() => {
      iam
        .validatePolicy(doc)
        .then((r) => live && setState(r))
        .catch(() => live && setState(null));
    }, 400);
    return () => {
      live = false;
      clearTimeout(t);
    };
  }, [doc, enabled]);
  return state;
}

export function PolicyEditor({ name }: { name: string | null }) {
  const existing = useData(async () => (name ? iam.policy(name) : null), [name]);
  if (name && existing.data === null) {
    return (
      <div className="stack stack--lg">
        <Breadcrumbs items={[{ label: "Policies", to: "/iam/policies" }, { label: name }]} />
        <Loader data={existing.data} error={existing.error}>
          {() => null}
        </Loader>
      </div>
    );
  }
  return <EditorBody key={name ?? "new"} policy={existing.data} onSaved={() => void existing.reload()} />;
}

function EditorBody({ policy, onSaved }: { policy: PolicyDetail | null; onSaved: () => void }) {
  const isNew = policy === null;
  const can = useCan();
  const readOnly = policy ? policy.builtin || !can("iam:CreatePolicyVersion") : !can("iam:CreatePolicy");
  const [name, setName] = useState("");
  const [copied] = useState(() => (policy ? null : takePendingCopy()));
  const [doc, setDoc] = useState(policy ? prettyJson(policy.document) : (copied ?? JSON.stringify(TEMPLATES["bucket-read"]!.doc, null, 2)));
  const [template, setTemplate] = useState(copied ? "" : "bucket-read");
  const [saved, setSaved] = useState(false);
  const [deleting, setDeleting] = useState(false);
  const [view, setView] = useState("json");
  const catalogue = useData(() => iam.policyCatalogue(), []);
  const bytes = useMemo(() => new TextEncoder().encode(doc).length, [doc]);
  const act = useAction();
  const dirty = isNew || prettyJson(policy.document) !== doc;
  const check = useValidation(doc, !readOnly);
  const valid = check !== null && check !== "checking" && check.valid;
  const attached = policy ? policy.attached_users.length + policy.attached_groups.length : 0;

  async function save() {
    setSaved(false);
    const n = isNew ? name.trim() : policy.name;
    const ok = await act.run(() => iam.putPolicy(n, doc));
    if (!ok) return;
    if (isNew) navigate(`/iam/policies/${encodeURIComponent(n)}`);
    else {
      setSaved(true);
      onSaved();
    }
  }

  return (
    <div className="stack stack--lg">
      <Breadcrumbs items={[{ label: "Policies", to: "/iam/policies" }, { label: policy?.name ?? "New policy" }]} />
      <EntityHeader
        icon={<Icon.Policies />}
        title={policy?.name ?? "New policy"}
        badges={policy ? policy.builtin ? <Badge tone="info">Built-in</Badge> : <Badge tone="neutral">Custom</Badge> : null}
        meta={policy ? `Created ${relative(policy.created_at)} · ${plural(policy.versions.length, "version")}` : "Identity policy in the AWS IAM JSON format"}
        actions={
          policy && !policy.builtin && can("iam:DeletePolicy") ? (
            <Button variant="danger" icon={<Icon.Delete />} onClick={() => setDeleting(true)}>
              Delete
            </Button>
          ) : null
        }
      />
      <div className="grid grid--editor">
        <Card title="Document" icon={<Icon.Edit />} actions={readOnly ? null : <ValidationBadge check={check} />}>
          <div className="stack">
            {readOnly ? <Alert tone="info">{policy?.builtin ? "Built-in policies are read-only. Copy the document into a new policy to customize it." : "You may read this policy but not change it."}</Alert> : null}
            {saved ? <Alert tone="success">Saved as a new version. Attached users get the change immediately.</Alert> : null}
            {act.error ? <Alert>{act.error}</Alert> : null}
            {isNew ? (
              <div className="grid grid--2">
                <Field label="Policy name" required autoFocus maxLength={128} value={name} autoComplete="off" onChange={(e) => setName(e.target.value)} placeholder="LogsReadOnly" />
                <Select
                  label="Start from template"
                  value={template}
                  onChange={(t) => {
                    setTemplate(t);
                    setDoc(JSON.stringify(TEMPLATES[t]!.doc, null, 2));
                  }}
                  placeholder={copied ? "Copied document" : undefined}
                  options={Object.entries(TEMPLATES).map(([value, t]) => ({ value, label: t.label }))}
                />
              </div>
            ) : null}
            <Segmented
              label="Editor view"
              hideLabel
              value={view}
              onChange={setView}
              options={[
                { value: "json", label: "JSON" },
                { value: "visual", label: "Visual" },
              ]}
            />
            {view === "json" ? (
              <TextArea
                label="Policy JSON"
                code
                rows={20}
                value={doc}
                onChange={setDoc}
                readOnly={readOnly}
                invalid={check !== null && check !== "checking" && !check.valid}
                hint={catalogue.data ? `${bytes} of ${catalogue.data.max_bytes} bytes` : undefined}
              />
            ) : (
              <Loader data={catalogue.data} error={catalogue.error}>
                {(c) => <PolicyBuilder doc={doc} onChange={setDoc} catalogue={c} readOnly={readOnly} />}
              </Loader>
            )}
            {check !== null && check !== "checking" && !check.valid ? (
              <Alert>
                <code className="mono">{check.path}</code> — {check.message}
              </Alert>
            ) : null}
            <div className="row">
              {readOnly ? (
                can("iam:CreatePolicy") ? <CopyToNew doc={doc} /> : null
              ) : (
                <>
                  <Button type="button" busy={act.busy} disabled={!valid || !dirty || (isNew && !name.trim())} icon={<Icon.Copied />} onClick={() => void save()}>
                    {isNew ? "Create policy" : "Save new version"}
                  </Button>
                  <Button variant="secondary" icon={<Icon.Sort />} onClick={() => setDoc(prettyJson(doc))}>
                    Format
                  </Button>
                </>
              )}
            </div>
          </div>
        </Card>
        <div className="stack">
          {policy ? (
            <Card title="Attached to" icon={<Icon.Users />}>
              <div className="stack">
                <ChipList empty="Not attached to anyone.">
                  {[
                    ...policy.attached_users.map((u) => (
                      <Chip key={"u:" + u} icon={<Icon.Account />} to={`/iam/users/${encodeURIComponent(u)}`}>
                        {u}
                      </Chip>
                    )),
                    ...policy.attached_groups.map((g) => (
                      <Chip key={"g:" + g} icon={<Icon.Groups />} to={`/iam/groups/${encodeURIComponent(g)}`}>
                        {g}
                      </Chip>
                    )),
                  ]}
                </ChipList>
              </div>
            </Card>
          ) : null}
          {policy && policy.versions.length > 1 ? (
            <Card title="History" icon={<Icon.Versioning />}>
              <div className="stack">
              <ol className="timeline">
                {[...policy.versions].reverse().map((v, i) => (
                  <li key={i}>
                    <span>
                      Version {policy.versions.length - i}
                      <span className="muted small" title={dateTime(v.created_at)}>
                        {" "}
                        · {relative(v.created_at)}
                      </span>
                    </span>
                    <Button variant="ghost" size="sm" onClick={() => (setDoc(prettyJson(v.document)), setSaved(false))}>
                      Load
                    </Button>
                  </li>
                ))}
              </ol>
              <p className="muted small">Load puts a version into the editor. Nothing changes until you save it.</p>
              </div>
            </Card>
          ) : null}
          <Card title="Reference" icon={<Icon.Info />}>
            <ul className="hints">
              <li>
                <code className="mono">Effect</code>: <code className="mono">Allow</code> or <code className="mono">Deny</code>. An explicit Deny always wins.
              </li>
              <li>
                Resources: <code className="mono">arn:noglobe:s3:::bucket/key*</code>, IAM: <code className="mono">arn:noglobe:iam:::user/name</code>
              </li>
              <li>
                Variables: <code className="mono">{"${aws:username}"}</code>, conditions such as <code className="mono">IpAddress</code> and <code className="mono">Bool aws:SecureTransport</code>.
              </li>
              <li>
                Test any change in the <Link to="/simulator">policy simulator</Link>.
              </li>
            </ul>
          </Card>
        </div>
      </div>
      {policy ? (
        <ConfirmDialog
          open={deleting}
          title={`Delete policy ${policy.name}?`}
          actionLabel="Delete policy"
          typeToConfirm={policy.name}
          busy={act.busy}
          error={act.error}
          onClose={() => (setDeleting(false), act.setError(null))}
          onConfirm={() => void act.run(() => iam.deletePolicy(policy.name)).then((ok) => ok && navigate("/iam/policies"))}
        >
          {attached ? `It is attached to ${plural(attached, "user or group", "users and groups")}; detach it first.` : "The policy and its version history are removed permanently."}
        </ConfirmDialog>
      ) : null}
    </div>
  );
}

function ValidationBadge({ check }: { check: PolicyCheck | "checking" | null }) {
  if (check === "checking") return <Badge tone="neutral">Checking…</Badge>;
  if (check === null) return null;
  return check.valid ? <Badge tone="success">Valid</Badge> : <Badge tone="danger">Invalid</Badge>;
}

let pendingCopy: string | null = null;
/** Hand a document to the "new policy" editor. */
export function takePendingCopy(): string | null {
  const d = pendingCopy;
  pendingCopy = null;
  return d;
}

function CopyToNew({ doc }: { doc: string }) {
  return (
    <Button
      variant="secondary"
      icon={<Icon.Copy />}
      onClick={() => {
        pendingCopy = doc;
        navigate("/iam/new-policy");
      }}
    >
      Copy into a new policy
    </Button>
  );
}
