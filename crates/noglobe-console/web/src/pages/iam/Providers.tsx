import { useState } from "react";
import { iam, type Provider, type ProviderInput, type ProviderTest } from "../../api";
import { dateTime, plural, relative } from "../../format";
import { useAction, useData } from "../../hooks";
import { Icon } from "../../icons";
import { navigate } from "../../router";
import { Alert, Art, Badge, Breadcrumbs, Button, Card, Checkbox, Chip, ChipList, ConfirmDialog, CopyButton, EntityHeader, Field, Link, ListEditor, Loader, Select, Table, Toolbar } from "../../ui";
import { AddPicker } from "./shared";

const LIST = "/security/sso";
const page = (id: string) => `${LIST}/${encodeURIComponent(id)}`;

export function Providers() {
  const { data, error } = useData(() => iam.providers(), []);
  return (
    <div className="stack stack--lg">
      <Toolbar>
        <p className="muted small">People sign in with OpenID Connect; their groups there decide what they may do here.</p>
        {error ? null : (
          <Button icon={<Icon.Add />} onClick={() => navigate("/security/new-sso")}>
            Add provider
          </Button>
        )}
      </Toolbar>
      <Card flush>
        <Loader data={data} error={error}>
          {(d) =>
            d.providers.length ? (
              <Table
                head={["Provider", "Issuer", "Status", "Users", "Changed"]}
                rows={d.providers.map((p) => ({
                  key: p.id,
                  cells: [
                    <div className="row">
                      <Icon.IdentityProviders className="row__icon" />
                      <Link to={page(p.id)} strong>
                        {p.display_name}
                      </Link>
                    </div>,
                    <code className="mono">{p.issuer}</code>,
                    <ProviderStatus p={p} />,
                    String(p.user_count),
                    <span title={dateTime(p.updated_at)}>{relative(p.updated_at)}</span>,
                  ],
                }))}
              />
            ) : (
              <div className="empty-art">
                <Art name="empty-users" />
                <p className="muted">No identity provider yet. Everyone signs in with a noglobe user name and password.</p>
              </div>
            )
          }
        </Loader>
      </Card>
    </div>
  );
}

function ProviderStatus({ p }: { p: Provider }) {
  return p.enabled ? <Badge tone="success">Enabled</Badge> : <Badge tone="neutral">Disabled</Badge>;
}

export function ProviderEditor({ id }: { id: string | null }) {
  const load = useData(async () => {
    const all = await iam.providers();
    const groups = await iam.groups().then((g) => g.map((x) => x.name)).catch(() => []);
    return { provider: id === null ? null : await iam.provider(id), base: all.redirect_base, groups };
  }, [id]);
  return (
    <div className="stack stack--lg">
      <Breadcrumbs items={[{ label: "Single sign-on (OIDC)", to: LIST }, { label: id ?? "New provider" }]} />
      <Loader data={load.data} error={load.error}>
        {(d) => <Editor old={d.provider} base={d.base} groups={d.groups} onSaved={() => void load.reload()} />}
      </Loader>
    </div>
  );
}

const slug = (s: string) =>
  s
    .toLowerCase()
    .replace(/[^a-z0-9]+/g, "-")
    .slice(0, 32)
    .replace(/^-|-$/g, "");

function Editor({ old, base, groups, onSaved }: { old: Provider | null; base: string | null; groups: string[]; onSaved: () => void }) {
  const [v, setV] = useState<ProviderInput>(
    old
      ? {
          display_name: old.display_name,
          enabled: old.enabled,
          issuer: old.issuer,
          client_id: old.client_id,
          scopes: old.scopes,
          username_claim: old.username_claim,
          groups_claim: old.groups_claim,
          group_mappings: old.group_mappings,
          default_groups: old.default_groups,
          create_users: old.create_users,
        }
      : { display_name: "", enabled: true, issuer: "", client_id: "", scopes: ["profile", "email"], username_claim: "preferred_username", groups_claim: "groups", group_mappings: {}, default_groups: [], create_users: true },
  );
  const [newId, setNewId] = useState<string | null>(null);
  const [secret, setSecret] = useState("");
  const [removeSecret, setRemoveSecret] = useState(false);
  const [tested, setTested] = useState<ProviderTest | null>(null);
  const [saved, setSaved] = useState(false);
  const [deleting, setDeleting] = useState(false);
  const act = useAction();
  const test = useAction();
  const del = useAction();
  const set = (p: Partial<ProviderInput>) => {
    setV((x) => ({ ...x, ...p }));
    setSaved(false);
  };
  const id = old?.id ?? newId ?? slug(v.display_name);
  const redirect = old?.redirect_uri ?? (base && id ? `${base}${id}/callback` : null);
  const mapped = Object.keys(v.group_mappings).length + v.default_groups.length > 0;

  const save = () =>
    void act
      .run(async () => {
        const b: ProviderInput = { ...v, groups_claim: v.groups_claim?.trim() || null, client_secret: secret || undefined, remove_client_secret: removeSecret && !secret };
        if (old) await iam.updateProvider(old.id, b);
        else await iam.createProvider({ ...b, id });
      })
      .then((ok) => {
        if (!ok) return;
        setSecret("");
        setRemoveSecret(false);
        if (old) {
          setSaved(true);
          onSaved();
        } else navigate(page(id));
      });

  return (
    <>
      <EntityHeader
        icon={<Icon.IdentityProviders />}
        title={old?.display_name ?? "New provider"}
        badges={old ? <ProviderStatus p={old} /> : undefined}
        meta={old ? `${plural(old.user_count, "user")} · changed ${relative(old.updated_at)}` : "OpenID Connect: Keycloak, Entra ID, Okta, Google Workspace and others"}
        actions={
          <>
            {old ? (
              <Button variant="danger" icon={<Icon.Delete />} onClick={() => setDeleting(true)}>
                Delete
              </Button>
            ) : null}
            <Button icon={<Icon.Copied />} busy={act.busy} disabled={!v.display_name.trim() || !v.issuer.trim() || !v.client_id.trim() || !id} onClick={save}>
              {old ? "Save changes" : "Add provider"}
            </Button>
          </>
        }
      />
      {act.error ? <Alert>{act.error}</Alert> : null}
      {saved ? <Alert tone="success">Saved.</Alert> : null}
      {mapped ? null : <Alert tone="info">Nobody new can sign in yet: map at least one provider group, or choose groups for everyone.</Alert>}
      <div className="grid grid--2">
        <Card title="Connection" icon={<Icon.Network />}>
          <div className="stack">
            <Field label="Name" required maxLength={64} placeholder="Corp SSO" hint="Shown on the sign-in button." value={v.display_name} onChange={(e) => set({ display_name: e.target.value })} />
            {old ? null : <Field label="Identifier" className="mono" maxLength={32} hint="Part of the redirect address; it cannot be changed later." value={id} onChange={(e) => setNewId(e.target.value)} />}
            <div className="picker">
              <Field
                label="Issuer URL"
                required
                type="url"
                className="mono"
                spellCheck={false}
                placeholder="https://id.example.com/realms/main"
                value={v.issuer}
                onChange={(e) => {
                  set({ issuer: e.target.value.trim() });
                  setTested(null);
                }}
              />
              <Button variant="secondary" busy={test.busy} disabled={!v.issuer} onClick={() => void test.run(async () => setTested(await iam.testProvider(v.issuer))).then((ok) => ok || setTested(null))}>
                Test
              </Button>
            </div>
            {test.error ? <Alert>{test.error}</Alert> : null}
            {tested ? (
              <Alert tone="success">
                The provider answers. {plural(tested.signing_keys, "signing key")}, {tested.signing_algorithms.join(", ") || "algorithms not listed"}.
              </Alert>
            ) : null}
            <Field label="Client ID" required className="mono" autoComplete="off" value={v.client_id} onChange={(e) => set({ client_id: e.target.value.trim() })} />
            <Field
              label="Client secret"
              type="password"
              autoComplete="new-password"
              disabled={removeSecret}
              placeholder={old?.has_client_secret ? "Stored. Leave empty to keep it" : ""}
              hint="Stored encrypted and never shown again. Leave empty for a public client."
              value={secret}
              onChange={(e) => setSecret(e.target.value)}
            />
            {old?.has_client_secret ? <Checkbox label="Remove the stored secret" checked={removeSecret} onChange={setRemoveSecret} /> : null}
            <Checkbox label="Offer this provider on the sign-in page" checked={v.enabled} onChange={(enabled) => set({ enabled })} />
          </div>
        </Card>
        <Card title="At the provider" icon={<Icon.ExternalLink />}>
          <div className="stack">
            <p className="muted small">Register noglobe there as a web application with this redirect address:</p>
            {redirect ? (
              <div className="row">
                <code className="mono wrap">{redirect}</code>
                <CopyButton value={redirect} label="Copy redirect address" />
              </div>
            ) : base ? (
              <p className="muted small">Enter a name first.</p>
            ) : (
              <Alert tone="warning">Set auth.public_url in the server configuration first.</Alert>
            )}
            <ul className="hints">
              <li>Flow: authorization code with PKCE (S256).</li>
              <li>ID tokens must be signed with EdDSA, ECDSA or RSA (2048 bits or more).</li>
              <li>Include the user name and the groups in the ID token or the userinfo answer.</li>
              <li>Administrators still confirm with their noglobe two-factor code.</li>
            </ul>
            <ListEditor label="Scopes" items={v.scopes} onChange={(scopes) => set({ scopes })} placeholder="groups" empty="Only openid is requested." />
          </div>
        </Card>
      </div>
      <Card title="Users and groups" icon={<Icon.Groups />}>
        <div className="stack stack--lg">
          <div className="grid grid--pair">
            <Field label="User name claim" className="mono" value={v.username_claim} onChange={(e) => set({ username_claim: e.target.value.trim() })} hint="Used once, when the user is created." />
            <Field label="Groups claim" className="mono" value={v.groups_claim ?? ""} onChange={(e) => set({ groups_claim: e.target.value.trim() })} hint="A path such as realm_access.roles also works." />
          </div>
          <Checkbox label="Create a user at the first sign-in" checked={v.create_users} onChange={(create_users) => set({ create_users })} />
          <Mappings value={v.group_mappings} groups={groups} onChange={(group_mappings) => set({ group_mappings })} />
          <div className="stack stack--md">
            <h3 className="subhead">Groups for everyone who signs in here</h3>
            <ChipList empty="None. Only people in a mapped group get in.">
              {v.default_groups.map((g) => (
                <Chip key={g} icon={<Icon.Groups />} removeLabel={`Remove default ${g}`} onRemove={() => set({ default_groups: v.default_groups.filter((x) => x !== g) })}>
                  {g}
                </Chip>
              ))}
            </ChipList>
            <AddPicker label="Default group" actionLabel="Add" options={groups} present={v.default_groups} onAdd={async (g) => (set({ default_groups: [...v.default_groups, g] }), true)} />
          </div>
        </div>
      </Card>
      {old ? (
        <ConfirmDialog
          open={deleting}
          title={`Delete ${old.display_name}?`}
          actionLabel="Delete provider"
          typeToConfirm={old.id}
          busy={del.busy}
          error={del.error}
          onClose={() => (setDeleting(false), del.setError(null))}
          onConfirm={() => void del.run(() => iam.deleteProvider(old.id)).then((ok) => ok && navigate(LIST))}
        >
          {plural(old.user_count, "user is", "users are")} signed out and can no longer sign in this way. Accounts and access keys stay.
        </ConfirmDialog>
      ) : null}
    </>
  );
}

/** Provider group → local groups, one chip per pair. */
function Mappings({ value, groups, onChange }: { value: Record<string, string[]>; groups: string[]; onChange: (v: Record<string, string[]>) => void }) {
  const [external, setExternal] = useState("");
  const [local, setLocal] = useState("");
  const pairs = Object.entries(value).flatMap(([ext, l]) => l.map((g) => [ext, g] as const));
  const add = () => {
    const ext = external.trim();
    onChange({ ...value, [ext]: [...new Set([...(value[ext] ?? []), local])] });
    setExternal("");
    setLocal("");
  };
  const remove = (ext: string, g: string) => {
    const { [ext]: list = [], ...rest } = value;
    const left = list.filter((x) => x !== g);
    onChange(left.length ? { ...rest, [ext]: left } : rest);
  };
  return (
    <div className="stack stack--md">
      <h3 className="subhead">Group mapping</h3>
      <ChipList empty="No provider group is mapped.">
        {pairs.map(([ext, g]) => (
          <Chip key={`${ext} ${g}`} icon={<Icon.Groups />} removeLabel={`Remove ${ext} to ${g}`} onRemove={() => remove(ext, g)}>
            <code>{ext}</code> → {g}
          </Chip>
        ))}
      </ChipList>
      <div className="mapping">
        <Field label="Provider group" className="mono" autoComplete="off" placeholder="storage-admins" value={external} onChange={(e) => setExternal(e.target.value)} />
        <Select label="noglobe group" value={local} onChange={setLocal} placeholder="Choose…" options={groups.map((g) => ({ value: g }))} />
        <Button variant="secondary" icon={<Icon.Add />} disabled={!external.trim() || !local} onClick={add}>
          Map
        </Button>
      </div>
      {groups.length ? null : <p className="muted small">Create a group first; its policies decide what the people in it may do.</p>}
    </div>
  );
}
