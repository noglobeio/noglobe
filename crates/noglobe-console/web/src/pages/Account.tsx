import { useState, type FormEvent } from "react";
import { api, errorText, iam, type Session } from "../api";
import { useData } from "../hooks";
import { MfaSetupModal } from "./Auth";
import { SessionTable } from "./iam/shared";
import { Icon } from "../icons";
import { Alert, Badge, Button, Card, Field, KeyValue, Loader, UsernameHint } from "../ui";

export function Account({ session, onChanged }: { session: Session; onChanged: () => void }) {
  const [current, setCurrent] = useState("");
  const [next, setNext] = useState("");
  const [confirm, setConfirm] = useState("");
  const [error, setError] = useState<string | null>(null);
  const [done, setDone] = useState(false);
  const [busy, setBusy] = useState(false);
  const [enrolling, setEnrolling] = useState(false);
  const sessions = useData(() => iam.sessions(session.user), [session.user]);

  async function submit(e: FormEvent) {
    e.preventDefault();
    setError(null);
    setDone(false);
    if (next !== confirm) {
      setError("The new passwords do not match.");
      return;
    }
    setBusy(true);
    try {
      await api.changePassword(current, next);
      setDone(true);
      setCurrent("");
      setNext("");
      setConfirm("");
      onChanged();
      void sessions.reload();
    } catch (err) {
      setError(errorText(err));
    } finally {
      setBusy(false);
    }
  }

  return (
    <div className="stack stack--lg">
      <div className="grid grid--2">
        <Card title="Profile" icon={<Icon.Account />}>
          <KeyValue
            items={[
              ["User name", session.user],
              ["Role", session.is_root ? <Badge tone="warning">root</Badge> : <Badge tone="neutral">{session.permissions.length ? "administrator" : "user"}</Badge>],
              ["Two-factor", session.mfa_enrolled ? (
                <Badge tone="success">Enabled</Badge>
              ) : (
                <Button variant="secondary" size="sm" icon={<Icon.Mfa />} onClick={() => setEnrolling(true)}>
                  Set up two-factor
                </Button>
              )],
              [
                "Session ends",
                <span>
                  {new Date(session.expires_at_unix * 1000).toLocaleString()}
                  <span className="muted small"> · or after {Math.round(session.idle_timeout_secs / 60)} min idle</span>
                </span>,
              ],
            ]}
          />
        </Card>
        {session.has_password ? (
          <Card title="Change password" icon={<Icon.Lock />}>
            <div className="stack">
              {done ? <Alert tone="success">Password changed. Your other sessions were signed out.</Alert> : null}
              {error ? <Alert>{error}</Alert> : null}
              <form onSubmit={submit} className="stack">
                <UsernameHint value={session.user} />
                <Field label="Current password" type="password" autoComplete="current-password" required value={current} onChange={(e) => setCurrent(e.target.value)} />
                <Field
                  label="New password"
                  type="password"
                  autoComplete="new-password"
                  required
                  minLength={12}
                  hint="At least 12 characters. A passphrase of several words works well."
                  value={next}
                  onChange={(e) => setNext(e.target.value)}
                />
                <Field label="Confirm new password" type="password" autoComplete="new-password" required value={confirm} onChange={(e) => setConfirm(e.target.value)} />
                <Button type="submit" busy={busy} icon={<Icon.Copied />}>
                  Change password
                </Button>
              </form>
            </div>
          </Card>
        ) : (
          <Card title="Password" icon={<Icon.Lock />}>
            <p className="muted small">You sign in through your organization, so there is no password to manage here.</p>
          </Card>
        )}
      </div>
      <Card title="Where you are signed in" icon={<Icon.Sessions />}>
        <Loader data={sessions.data} error={sessions.error}>
          {(list) => <SessionTable own sessions={list} onChanged={() => void sessions.reload()} />}
        </Loader>
      </Card>
      <MfaSetupModal
        user={session.user}
        hasPassword={session.has_password}
        open={enrolling}
        onClose={() => setEnrolling(false)}
        onDone={() => {
          setEnrolling(false);
          onChanged();
          void sessions.reload();
        }}
      />
    </div>
  );
}
