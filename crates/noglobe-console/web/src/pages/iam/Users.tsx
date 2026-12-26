import { useMemo, useState } from "react";
import { iam, type UserSummary } from "../../api";
import { generatePassword, relative, dateTime } from "../../format";
import { useCan } from "../../can";
import { useAction, useData } from "../../hooks";
import { Icon } from "../../icons";
import { navigate } from "../../router";
import { Alert, Art, Avatar, Badge, Button, Card, Chip, ChipList, CopyButton, Field, Link, Loader, Modal, SearchField, Table, Tag, Toolbar } from "../../ui";
import { AddPicker } from "./shared";

export function UserStatusBadges({ u }: { u: UserSummary }) {
  return (
    <>
      {u.status === "active" ? <Badge tone="success">Active</Badge> : <Badge tone="neutral">Disabled</Badge>}
      {u.locked ? <Badge tone="danger">Locked</Badge> : null}
    </>
  );
}

export function Users() {
  const { data, error, reload } = useData(() => iam.users(), []);
  const [q, setQ] = useState("");
  const [creating, setCreating] = useState(false);
  const can = useCan();
  const shown = useMemo(() => (data ?? []).filter((u) => u.name.toLowerCase().includes(q.trim().toLowerCase())), [data, q]);

  return (
    <div className="stack stack--lg">
      <Toolbar>
        <SearchField value={q} onChange={setQ} placeholder="Search users" />
        {!error && can("iam:CreateUser") ? (
          <Button icon={<Icon.Add />} onClick={() => setCreating(true)}>
            Create user
          </Button>
        ) : null}
      </Toolbar>
      <Card flush>
        <Loader data={data} error={error}>
          {() =>
            shown.length ? (
              <Table
                head={["User", "Status", "Two-factor", "Groups", "Policies", "Created"]}
                rows={shown.map((u) => ({
                  key: u.name,
                  cells: [
                    <div className="row">
                      <Avatar name={u.name} />
                      <Link to={`/iam/users/${encodeURIComponent(u.name)}`} strong>
                        {u.name}
                      </Link>
                      {u.is_root ? <Tag>root</Tag> : null}
                    </div>,
                    <div className="row">
                      <UserStatusBadges u={u} />
                    </div>,
                    u.mfa_enabled ? <Badge tone="success">Enabled</Badge> : <Badge tone="warning">Off</Badge>,
                    u.groups.length ? u.groups.join(", ") : <span className="muted">—</span>,
                    u.is_root ? <span className="muted">All (root)</span> : u.policies.length ? u.policies.join(", ") : <span className="muted">—</span>,
                    <span title={dateTime(u.created_at)}>{relative(u.created_at)}</span>,
                  ],
                }))}
              />
            ) : (
              <div className="empty-art">
                <Art name={q ? "no-results" : "empty-users"} />
                <p className="muted">{q ? `No user matches “${q}”.` : "No users yet."}</p>
              </div>
            )
          }
        </Loader>
      </Card>
      <CreateUserModal
        open={creating}
        onClose={() => setCreating(false)}
        onCreated={(name) => {
          setCreating(false);
          void reload();
          navigate(`/iam/users/${encodeURIComponent(name)}`);
        }}
      />
    </div>
  );
}

function CreateUserModal({ open, onClose, onCreated }: { open: boolean; onClose: () => void; onCreated: (name: string) => void }) {
  const [name, setName] = useState("");
  const [password, setPassword] = useState("");
  const [shown, setShown] = useState(false);
  const [policies, setPolicies] = useState<string[]>([]);
  const [groups, setGroups] = useState<string[]>([]);
  const can = useCan();
  const opts = useData(
    async () =>
      open
        ? {
            policies: can("iam:AttachUserPolicy") && can("iam:ListPolicies") ? (await iam.policies()).map((p) => p.name) : null,
            groups: can("iam:AddUserToGroup") && can("iam:ListGroups") ? (await iam.groups()).map((g) => g.name) : null,
          }
        : null,
    [open, can],
  );
  const act = useAction();

  function close() {
    setName("");
    setPassword("");
    setShown(false);
    setPolicies([]);
    setGroups([]);
    act.setError(null);
    onClose();
  }

  return (
    <Modal
      open={open}
      title="Create user"
      onClose={close}
      onSubmit={() =>
        void act.run(() => iam.createUser({ name: name.trim(), password: password || undefined, policies, groups })).then((ok) => {
          if (ok) {
            const n = name.trim();
            close();
            onCreated(n);
          }
        })
      }
      footer={
        <>
          <Button variant="secondary" onClick={close}>
            Cancel
          </Button>
          <Button type="submit" busy={act.busy} icon={<Icon.Users />}>
            Create user
          </Button>
        </>
      }
    >
      <div className="stack">
        {act.error ? <Alert>{act.error}</Alert> : null}
        <Field label="User name" required autoFocus autoComplete="off" spellCheck={false} maxLength={64} value={name} onChange={(e) => setName(e.target.value)} hint="Letters of any alphabet, digits and + = , . @ _ -" />
        <div className="stack stack--sm">
          <Field
            label="Initial password"
            type={shown ? "text" : "password"}
            autoComplete="new-password"
            minLength={12}
            value={password}
            className={shown ? "mono" : undefined}
            onChange={(e) => {
              setPassword(e.target.value);
              setShown(false);
            }}
            hint="Optional: leave empty for an access-key-only account. Share it over a secure channel."
          />
          <div className="row">
            <Button
              variant="secondary"
              size="sm"
              icon={<Icon.Refresh />}
              onClick={() => {
                setPassword(generatePassword());
                setShown(true);
              }}
            >
              Generate strong password
            </Button>
            {shown && password ? <CopyButton value={password} label="Copy password" /> : null}
          </div>
        </div>
        {opts.data ? (
          <>
            {opts.data.policies ? (
            <div className="stack stack--sm">
              <AddPicker label="Policies" actionLabel="Add" options={opts.data.policies} present={policies} onAdd={async (p) => (setPolicies([...policies, p]), true)} />
              <ChipList empty="No policies: the user cannot sign in to the console yet.">
                {policies.map((p) => (
                  <Chip key={p} icon={<Icon.Policies />} removeLabel={`Remove ${p}`} onRemove={() => setPolicies(policies.filter((x) => x !== p))}>
                    {p}
                  </Chip>
                ))}
              </ChipList>
            </div>
            ) : null}
            {opts.data.groups?.length ? (
              <div className="stack stack--sm">
                <AddPicker label="Groups" actionLabel="Add" options={opts.data.groups} present={groups} onAdd={async (g) => (setGroups([...groups, g]), true)} />
                <ChipList empty="Not in any group.">
                  {groups.map((g) => (
                    <Chip key={g} icon={<Icon.Groups />} removeLabel={`Remove ${g}`} onRemove={() => setGroups(groups.filter((x) => x !== g))}>
                      {g}
                    </Chip>
                  ))}
                </ChipList>
              </div>
            ) : null}
          </>
        ) : null}
        <p className="muted small">Users with IAM or admin permissions must set up two-factor authentication at their first sign-in.</p>
      </div>
    </Modal>
  );
}
