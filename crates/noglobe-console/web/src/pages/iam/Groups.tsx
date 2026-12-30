import { useMemo, useState } from "react";
import { iam, type GroupDetail } from "../../api";
import { dateTime, plural, relative } from "../../format";
import { useCan } from "../../can";
import { useAction, useData } from "../../hooks";
import { Icon } from "../../icons";
import { navigate } from "../../router";
import { Alert, Art, Breadcrumbs, Button, Card, Chip, ChipList, ConfirmDialog, EntityHeader, Field, Link, Loader, Modal, SearchField, Table, Toolbar } from "../../ui";
import { AddPicker } from "./shared";

export function Groups() {
  const { data, error } = useData(() => iam.groups(), []);
  const [q, setQ] = useState("");
  const [creating, setCreating] = useState(false);
  const [name, setName] = useState("");
  const act = useAction();
  const can = useCan();
  const shown = useMemo(() => (data ?? []).filter((g) => g.name.toLowerCase().includes(q.trim().toLowerCase())), [data, q]);
  const close = () => (setCreating(false), setName(""), act.setError(null));

  return (
    <div className="stack stack--lg">
      <Toolbar>
        <SearchField value={q} onChange={setQ} placeholder="Search groups" />
        {!error && can("iam:CreateGroup") ? (
          <Button icon={<Icon.Add />} onClick={() => setCreating(true)}>
            Create group
          </Button>
        ) : null}
      </Toolbar>
      <Card flush>
        <Loader data={data} error={error}>
          {() =>
            shown.length ? (
              <Table
                head={["Group", "Members", "Policies", "Created"]}
                rows={shown.map((g) => ({
                  key: g.name,
                  cells: [
                    <div className="row">
                      <Icon.Groups className="row__icon" />
                      <Link to={`/iam/groups/${encodeURIComponent(g.name)}`} strong>
                        {g.name}
                      </Link>
                    </div>,
                    String(g.members.length),
                    g.policies.length ? g.policies.join(", ") : <span className="muted">—</span>,
                    <span title={dateTime(g.created_at)}>{relative(g.created_at)}</span>,
                  ],
                }))}
              />
            ) : (
              <div className="empty-art">
                <Art name={q ? "no-results" : "empty-users"} />
                <p className="muted">{q ? `No group matches “${q}”.` : "No groups yet. Groups let you grant policies to many users at once."}</p>
              </div>
            )
          }
        </Loader>
      </Card>
      <Modal
        open={creating}
        title="Create group"
        onClose={close}
        onSubmit={() =>
          void act.run(() => iam.createGroup(name.trim())).then((ok) => {
            if (ok) {
              const n = name.trim();
              close();
              navigate(`/iam/groups/${encodeURIComponent(n)}`);
            }
          })
        }
        footer={
          <>
            <Button variant="secondary" onClick={close}>
              Cancel
            </Button>
            <Button type="submit" busy={act.busy} icon={<Icon.Groups />}>
              Create group
            </Button>
          </>
        }
      >
        <div className="stack">
          {act.error ? <Alert>{act.error}</Alert> : null}
          <Field label="Group name" required autoFocus autoComplete="off" maxLength={128} value={name} onChange={(e) => setName(e.target.value)} placeholder="analysts" />
        </div>
      </Modal>
    </div>
  );
}

export function GroupDetailPage({ name }: { name: string }) {
  const group = useData(() => iam.group(name), [name]);
  const can = useCan();
  const opts = useData(
    async () => ({
      users: can("iam:AddUserToGroup") && can("iam:ListUsers") ? (await iam.users()).filter((u) => !u.is_root).map((u) => u.name) : null,
      policies: can("iam:AttachGroupPolicy") && can("iam:ListPolicies") ? (await iam.policies()).map((p) => p.name) : null,
    }),
    [can],
  );
  const [deleting, setDeleting] = useState(false);
  const act = useAction();
  const reload = () => void group.reload();
  const run = (fn: () => Promise<unknown>) => act.run(fn).then((ok) => (ok && reload(), ok));

  return (
    <div className="stack stack--lg">
      <Breadcrumbs items={[{ label: "Groups", to: "/iam/groups" }, { label: name }]} />
      <Loader data={group.data} error={group.error}>
        {(g: GroupDetail) => (
          <>
            <EntityHeader
              icon={<Icon.Groups />}
              title={g.name}
              meta={`Created ${relative(g.created_at)} · ${plural(g.members.length, "member")}`}
              actions={
                can("iam:DeleteGroup") ? (
                  <Button variant="danger" icon={<Icon.Delete />} onClick={() => setDeleting(true)}>
                    Delete group
                  </Button>
                ) : null
              }
            />
            {act.error && !deleting ? <Alert>{act.error}</Alert> : null}
            <div className="grid grid--2">
              <Card title="Members" icon={<Icon.Users />}>
                <div className="stack">
                  <ChipList empty="No members yet.">
                    {g.members.map((u) => (
                      <Chip key={u} icon={<Icon.Account />} to={`/iam/users/${encodeURIComponent(u)}`} removeLabel={`Remove ${u}`} onRemove={!can("iam:RemoveUserFromGroup") ? undefined : () => void run(() => iam.removeMember(g.name, u))}>
                        {u}
                      </Chip>
                    ))}
                  </ChipList>
                  {opts.data?.users ? <AddPicker label="Add member" actionLabel="Add" options={opts.data.users} present={g.members} onAdd={(u) => run(() => iam.addMember(g.name, u))} /> : null}
                </div>
              </Card>
              <Card title="Policies" icon={<Icon.Policies />}>
                <div className="stack">
                  <p className="muted small">Every member gets these permissions.</p>
                  <ChipList empty="No policies attached.">
                    {g.policies.map((p) => (
                      <Chip key={p} icon={<Icon.Policies />} to={`/iam/policies/${encodeURIComponent(p)}`} removeLabel={`Detach ${p}`} onRemove={!can("iam:DetachGroupPolicy") ? undefined : () => void run(() => iam.detachGroupPolicy(g.name, p))}>
                        {p}
                      </Chip>
                    ))}
                  </ChipList>
                  {opts.data?.policies ? <AddPicker label="Attach policy" actionLabel="Attach" options={opts.data.policies} present={g.policies} onAdd={(p) => run(() => iam.attachGroupPolicy(g.name, p))} /> : null}
                </div>
              </Card>
            </div>
            <ConfirmDialog
              open={deleting}
              title={`Delete group ${g.name}?`}
              actionLabel="Delete group"
              typeToConfirm={g.name}
              busy={act.busy}
              error={act.error}
              onClose={() => (setDeleting(false), act.setError(null))}
              onConfirm={() => void act.run(() => iam.deleteGroup(g.name)).then((ok) => ok && navigate("/iam/groups"))}
            >
              {g.members.length ? "Remove all members first — a group with members cannot be deleted." : "The group and its policy attachments are removed. Users are not affected."}
            </ConfirmDialog>
          </>
        )}
      </Loader>
    </div>
  );
}
