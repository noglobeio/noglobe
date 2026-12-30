import { useState, type ReactNode } from "react";
import { iam, type UserDetail as Detail } from "../../api";
import { dateTime, generatePassword, plural, relative } from "../../format";
import { useCan } from "../../can";
import { useAction, useData } from "../../hooks";
import { Icon } from "../../icons";
import { navigate } from "../../router";
import { Alert, Badge, Breadcrumbs, Button, Card, Chip, ChipList, ConfirmDialog, CopyButton, EntityHeader, Field, KeyValue, Loader, Modal, Tag } from "../../ui";
import { UserStatusBadges } from "./Users";
import { AddPicker, CreateKeyModal, KeyTable, SessionTable } from "./shared";

type Dialog = null | "delete" | "disable" | "password" | "mfa" | "key";

export function UserDetail({ name }: { name: string }) {
  const user = useData(() => iam.user(name), [name]);
  const sessions = useData(() => iam.sessions(name), [name]);
  const can = useCan();
  const opts = useData(
    async () => ({
      policies: can("iam:AttachUserPolicy") && can("iam:ListPolicies") ? (await iam.policies()).map((p) => p.name) : null,
      groups: can("iam:AddUserToGroup") && can("iam:ListGroups") ? (await iam.groups()).map((g) => g.name) : null,
    }),
    [can],
  );
  const [dialog, setDialog] = useState<Dialog>(null);
  const act = useAction();
  const reload = () => {
    void user.reload();
    void sessions.reload();
  };
  const close = () => {
    setDialog(null);
    act.setError(null);
  };
  const go = (fn: () => Promise<unknown>, after?: () => void) =>
    void act.run(fn).then((ok) => {
      if (ok) {
        close();
        (after ?? reload)();
      }
    });

  return (
    <div className="stack stack--lg">
      <Breadcrumbs items={[{ label: "Users", to: "/iam/users" }, { label: name }]} />
      <Loader data={user.data} error={user.error}>
        {(u: Detail) => (
          <>
            <EntityHeader
              icon={<Icon.Account />}
              title={u.name}
              badges={
                <>
                  {u.is_root ? <Tag>root</Tag> : null}
                  <UserStatusBadges u={u} />
                  {u.is_self ? <Badge tone="info">You</Badge> : null}
                </>
              }
              meta={`Created ${relative(u.created_at)}`}
              actions={
                u.is_self || !u.can_manage ? null : (
                  <>
                    {!can("iam:UpdateUser") ? null : u.status === "active" ? (
                      <Button variant="secondary" icon={<Icon.Lock />} onClick={() => setDialog("disable")}>
                        Disable
                      </Button>
                    ) : (
                      <Button variant="secondary" icon={<Icon.Unlock />} busy={act.busy} onClick={() => go(() => iam.setUserStatus(u.name, "active"))}>
                        Enable
                      </Button>
                    )}
                    {can("iam:SetUserPassword") ? (
                      <Button variant="secondary" icon={<Icon.MasterKey />} onClick={() => setDialog("password")}>
                        Reset password
                      </Button>
                    ) : null}
                    {u.mfa_enabled && can("iam:DeactivateMFADevice") ? (
                      <Button variant="secondary" icon={<Icon.Mfa />} onClick={() => setDialog("mfa")}>
                        Reset MFA
                      </Button>
                    ) : null}
                    {u.is_root || !can("iam:DeleteUser") ? null : (
                      <Button variant="danger" icon={<Icon.Delete />} onClick={() => setDialog("delete")}>
                        Delete
                      </Button>
                    )}
                  </>
                )
              }
            />
            {act.error && dialog === null ? <Alert>{act.error}</Alert> : null}
            {u.can_manage ? null : <Alert tone="info">{u.is_root ? "Only the root user can change this account." : "This user has rights that you do not have, so you cannot change the account."}</Alert>}
            <div className="grid grid--3">
              <Card title="Security" icon={<Icon.ShieldCheck />}>
                <KeyValue
                  items={[
                    ["Password", u.password_set ? <span title={u.password_changed_at ? dateTime(u.password_changed_at) : undefined}>Set{u.password_changed_at ? ` · changed ${relative(u.password_changed_at)}` : ""}</span> : <Badge tone="neutral">Not set</Badge>],
                    ["Two-factor", u.mfa_enabled ? <Badge tone="success">Enabled</Badge> : <Badge tone="warning">Not enabled</Badge>],
                    ["Sign-in", u.locked ? <Badge tone="danger">Locked after failed attempts</Badge> : <Badge tone="success">Allowed</Badge>],
                    ...(u.external_identity
                      ? ([["Single sign-on", <span title={`${u.external_identity.issuer} · ${u.external_identity.subject} · last sign-in ${dateTime(u.external_identity.last_login)}`}>{u.external_identity.provider}</span>]] as [string, ReactNode][])
                      : []),
                    ["Sessions", String(u.session_count)],
                  ]}
                />
              </Card>
              <Card title="Policies" icon={<Icon.Policies />}>
                {u.is_root ? (
                  <p className="muted small">The root user is allowed everything; policies do not apply.</p>
                ) : (
                  <div className="stack">
                    <ChipList empty="No policies attached directly.">
                      {u.policies.map((p) => (
                        <Chip key={p} icon={<Icon.Policies />} to={`/iam/policies/${encodeURIComponent(p)}`} removeLabel={`Detach ${p}`} onRemove={!u.can_manage || !can("iam:DetachUserPolicy") ? undefined : () => go(() => iam.detachUserPolicy(u.name, p))}>
                          {p}
                        </Chip>
                      ))}
                    </ChipList>
                    {opts.data?.policies && u.can_manage ? (
                      <AddPicker label="Attach policy" actionLabel="Attach" options={opts.data.policies} present={u.policies} onAdd={(p) => act.run(() => iam.attachUserPolicy(u.name, p)).then((ok) => (ok && reload(), ok))} />
                    ) : null}
                  </div>
                )}
              </Card>
              <Card title="Groups" icon={<Icon.Groups />}>
                <div className="stack">
                  <ChipList empty="Not a member of any group.">
                    {u.groups.map((g) => (
                      <Chip key={g} icon={<Icon.Groups />} to={`/iam/groups/${encodeURIComponent(g)}`} removeLabel={`Remove from ${g}`} onRemove={!u.can_manage || !can("iam:RemoveUserFromGroup") ? undefined : () => go(() => iam.removeMember(g, u.name))}>
                        {g}
                      </Chip>
                    ))}
                  </ChipList>
                  {opts.data?.groups && u.can_manage ? (
                    <AddPicker label="Add to group" actionLabel="Add" options={opts.data.groups} present={u.groups} onAdd={(g) => act.run(() => iam.addMember(g, u.name)).then((ok) => (ok && reload(), ok))} />
                  ) : null}
                </div>
              </Card>
            </div>
            <Card
              title="Access keys"
              icon={<Icon.AccessKeys />}
              actions={
                u.can_manage && (can("iam:CreateAccessKey") || can("iam:CreateServiceAccount")) ? (
                  <Button size="sm" icon={<Icon.Add />} onClick={() => setDialog("key")}>
                    Create access key
                  </Button>
                ) : null
              }
            >
              <KeyTable keys={u.access_keys} readOnly={!u.can_manage} onChanged={reload} />
            </Card>
            <Card title="Active sessions" icon={<Icon.Sessions />}>
              <Loader data={sessions.data} error={sessions.error}>
                {(s) => <SessionTable sessions={s} readOnly={!u.can_manage} own={u.is_self} onChanged={reload} />}
              </Loader>
            </Card>

            <CreateKeyModal user={u.name} open={dialog === "key"} onClose={close} onCreated={reload} />
            <ResetPasswordModal user={u.name} open={dialog === "password"} busy={act.busy} error={act.error} onClose={close} onSubmit={(pw) => go(() => iam.resetPassword(u.name, pw))} />
            <ConfirmDialog open={dialog === "disable"} title={`Disable ${u.name}?`} actionLabel="Disable user" busy={act.busy} error={act.error} onClose={close} onConfirm={() => go(() => iam.setUserStatus(u.name, "disabled"))}>
              The user is signed out everywhere and cannot sign in or use access keys until enabled again. Nothing is deleted.
            </ConfirmDialog>
            <ConfirmDialog open={dialog === "mfa"} title={`Reset two-factor for ${u.name}?`} actionLabel="Reset MFA" busy={act.busy} error={act.error} onClose={close} onConfirm={() => go(() => iam.resetMfa(u.name))}>
              Removes the user's authenticator and recovery codes and signs them out. If two-factor is required for them, they must enroll again at the next sign-in.
            </ConfirmDialog>
            <ConfirmDialog
              open={dialog === "delete"}
              title={`Delete ${u.name}?`}
              actionLabel="Delete user"
              typeToConfirm={u.name}
              busy={act.busy}
              error={act.error}
              onClose={close}
              onConfirm={() => go(() => iam.deleteUser(u.name), () => navigate("/iam/users"))}
            >
              The user, their {plural(u.access_keys.length, "access key")} and all sessions are permanently removed. Objects they wrote are kept.
            </ConfirmDialog>
          </>
        )}
      </Loader>
    </div>
  );
}

function ResetPasswordModal({ user, open, busy, error, onClose, onSubmit }: { user: string; open: boolean; busy: boolean; error: string | null; onClose: () => void; onSubmit: (pw: string) => void }) {
  const [pw, setPw] = useState("");
  const [shown, setShown] = useState(false);
  const close = () => {
    setPw("");
    setShown(false);
    onClose();
  };
  return (
    <Modal
      open={open}
      title={`Reset password for ${user}`}
      onClose={close}
      onSubmit={() => onSubmit(pw)}
      footer={
        <>
          <Button variant="secondary" onClick={close}>
            Cancel
          </Button>
          <Button type="submit" busy={busy} disabled={pw.length < 12} icon={<Icon.MasterKey />}>
            Set password
          </Button>
        </>
      }
    >
      <div className="stack">
        {error ? <Alert>{error}</Alert> : null}
        <Field label="New password" type={shown ? "text" : "password"} autoComplete="new-password" minLength={12} required value={pw} className={shown ? "mono" : undefined} onChange={(e) => (setPw(e.target.value), setShown(false))} />
        <div className="row">
          <Button variant="secondary" size="sm" icon={<Icon.Refresh />} onClick={() => (setPw(generatePassword()), setShown(true))}>
            Generate strong password
          </Button>
          {shown && pw ? <CopyButton value={pw} label="Copy password" /> : null}
        </div>
        <p className="muted small">All of the user's sessions are signed out. Share the new password over a secure channel.</p>
      </div>
    </Modal>
  );
}
