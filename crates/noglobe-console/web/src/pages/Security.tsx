// Security section: overview, every access key, every session.

import type { ReactNode } from "react";
import { security, type SecurityOverview } from "../api";
import { count } from "../format";
import { useCan } from "../can";
import { useData } from "../hooks";
import { Icon } from "../icons";
import { navigate } from "../router";
import { Badge, Button, Card, KeyValue, Link, Loader, Ring, Stat, type Tone } from "../ui";
import { KeyTable, SessionTable } from "./iam/shared";

interface Finding {
  tone: Tone;
  title: string;
  text: ReactNode;
  to?: string;
  /** Permission for the page behind the button. */
  needs?: string;
  action?: string;
}

const people = (names: string[]) => (
  <>
    {names.slice(0, 6).map((n, i) => (
      <span key={n}>
        {i ? ", " : ""}
        <Link to={`/iam/users/${encodeURIComponent(n)}`}>{n}</Link>
      </span>
    ))}
    {names.length > 6 ? ` and ${names.length - 6} more` : ""}
  </>
);

function findings(o: SecurityOverview): Finding[] {
  const out: Finding[] = [];
  const mfa = o.users.without_mfa;
  out.push(
    mfa.length
      ? { tone: "warning", title: `${count(mfa.length)} ${mfa.length === 1 ? "user signs" : "users sign"} in without two-factor`, text: people(mfa) }
      : { tone: "success", title: "Two-factor authentication", text: "Every active user with a password uses it. Administrators cannot work without it." },
  );
  if (o.users.locked.length) out.push({ tone: "warning", title: "Locked after failed sign-ins", text: people(o.users.locked) });
  out.push(
    o.keys.root
      ? { tone: "warning", title: `Root has ${count(o.keys.root)} access ${o.keys.root === 1 ? "key" : "keys"}`, text: "Root keys cannot be limited by a policy. Use a normal user or a service account for applications.", to: "/security/keys", needs: "iam:ListAccessKeys", action: "Review keys" }
      : { tone: "success", title: "Root access keys", text: "Root has none, so no application runs with unlimited rights." },
  );
  if (o.keys.old.length)
    out.push({ tone: "warning", title: `${count(o.keys.old.length)} access ${o.keys.old.length === 1 ? "key is" : "keys are"} older than 90 days`, text: "Replace long-lived keys regularly.", to: "/security/keys", needs: "iam:ListAccessKeys", action: "Review keys" });
  if (o.public.length)
    out.push({
      tone: o.public.some((b) => b.all) ? "warning" : "info",
      title: `${count(o.public.length)} ${o.public.length === 1 ? "bucket is" : "buckets are"} readable without an account`,
      text: (
        <>
          {o.public.slice(0, 6).map((b, i) => (
            <span key={b.bucket}>
              {i ? ", " : ""}
              <Link to={`/buckets/${encodeURIComponent(b.bucket)}`}>{b.bucket}</Link>
              {b.all ? " (everything)" : " (partly)"}
            </span>
          ))}
          {o.public.length > 6 ? ` and ${o.public.length - 6} more` : ""}. Check under Sharing that this is wanted.
        </>
      ),
    });
  else out.push({ tone: "success", title: "Public files", text: "Nothing can be read without an account or a link." });
  out.push(
    o.transport.tls
      ? { tone: "success", title: "Encrypted connections", text: "TLS is on." }
      : o.transport.loopback
        ? { tone: "info", title: "Connections are not encrypted", text: "The server only accepts connections from this computer. Before opening it to a network, set tls_cert_file and tls_key_file in the [s3] section, or put a TLS proxy in front." }
        : o.transport.proxied
          ? { tone: "info", title: "Encryption is left to a proxy", text: "console_without_tls is set, so this server trusts that a TLS proxy or a localhost-only port protects every connection. Make sure nothing else can reach it." }
        : { tone: "danger", title: "Connections are not encrypted", text: "The S3 API is reachable over the network without TLS. Set tls_cert_file and tls_key_file in the [s3] section, or put a TLS proxy in front of it." },
  );
  out.push(
    o.providers.enabled
      ? { tone: "success", title: "Single sign-on (OIDC)", text: `${count(o.providers.enabled)} provider${o.providers.enabled === 1 ? "" : "s"} enabled, ${count(o.users.external)} linked ${o.users.external === 1 ? "user" : "users"}.`, to: "/security/sso", needs: "admin:ConfigureIdentity", action: "Manage" }
      : { tone: "info", title: "Single sign-on (OIDC) is not set up", text: "Let people sign in with Keycloak, Entra ID, Google or another OpenID Connect provider.", to: "/security/sso", needs: "admin:ConfigureIdentity", action: "Set up" },
  );
  const rank: Record<Tone, number> = { danger: 0, warning: 1, info: 2, neutral: 3, success: 4 };
  return out.sort((a, b) => rank[a.tone] - rank[b.tone]);
}

const LABEL: Record<Tone, string> = { danger: "Fix now", warning: "Review", info: "Note", neutral: "", success: "OK" };

export function SecurityCenter() {
  const can = useCan();
  const { data, error } = useData(() => security.overview(), []);
  return (
    <Loader data={data} error={error}>
      {(o) => {
        const withPassword = o.users.with_mfa + o.users.without_mfa.length;
        return (
          <div className="stack stack--lg">
            <div className="grid grid--stats">
              <Stat icon={<Icon.Users />} label="Users" value={count(o.users.total)} />
              <Stat icon={<Icon.AccessKeys />} label="Active keys" value={count(o.keys.active)} />
              <Stat icon={<Icon.Sessions />} label="Open sessions" value={count(o.sessions)} />
              <Stat icon={<Icon.IdentityProviders />} label="OIDC providers" value={count(o.providers.enabled)} />
            </div>
            <Card title="Checks" icon={<Icon.ShieldCheck />} flush>
              <ul className="findings">
                {findings(o).map((f) => (
                  <li key={f.title} className="findings__item">
                    <Badge tone={f.tone}>{LABEL[f.tone]}</Badge>
                    <div className="findings__text">
                      <strong>{f.title}</strong>
                      <p className="muted small">{f.text}</p>
                    </div>
                    {f.to && (!f.needs || can(f.needs)) ? (
                      <Button variant="secondary" size="sm" onClick={() => navigate(f.to!)}>
                        {f.action}
                      </Button>
                    ) : null}
                  </li>
                ))}
              </ul>
            </Card>
            <div className="grid grid--2">
              <Card title="Two-factor coverage" icon={<Icon.Mfa />}>
                <div className="media">
                  <Ring value={o.users.with_mfa} max={withPassword} label="users" />
                  <p className="media__body muted small">Counts people who sign in with a noglobe password. Accounts from an identity provider use that provider's second factor.</p>
                </div>
              </Card>
              <Card title="Sign-in rules" icon={<Icon.Lock />}>
                <KeyValue
                  items={[
                    ["Lockout", `${o.limits.lockout_threshold} failed attempts, ${Math.round(o.limits.lockout_duration_secs / 60)} min`],
                    ["Idle sign-out", `${Math.round(o.limits.idle_timeout_secs / 60)} min`],
                    ["Longest session", `${Math.round(o.limits.session_lifetime_secs / 3600)} h`],
                    ["Passwords", "Argon2id"],
                    ["Stored secrets", "AES-256-GCM, sealed with the master key"],
                  ]}
                />
              </Card>
            </div>
          </div>
        );
      }}
    </Loader>
  );
}

export function AllKeys() {
  const { data, error, reload } = useData(() => security.keys(), []);
  return (
    <Card title="Access keys of all users" icon={<Icon.AccessKeys />} flush>
      <Loader data={data} error={error}>
        {(k) => <KeyTable keys={k} showOwner onChanged={() => void reload()} />}
      </Loader>
    </Card>
  );
}

export function AllSessions() {
  const { data, error, reload } = useData(() => security.sessions(), []);
  return (
    <Card title="Open console sessions" icon={<Icon.Sessions />} flush>
      <Loader data={data} error={error}>
        {(s) => <SessionTable sessions={s} onChanged={() => void reload()} />}
      </Loader>
    </Card>
  );
}
