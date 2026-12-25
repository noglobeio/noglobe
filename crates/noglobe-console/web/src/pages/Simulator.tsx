import { useState, type FormEvent } from "react";
import { api, errorText, type Simulation } from "../api";
import { Icon } from "../icons";
import { Alert, Badge, Button, Card, Empty, Field, Result, Table } from "../ui";

const ACTIONS = ["s3:GetObject", "s3:PutObject", "s3:DeleteObject", "s3:ListBucket", "iam:CreateUser", "admin:ServerInfo"];

const REASONS: Record<string, string> = {
  Allowed: "An Allow statement matched and no Deny did.",
  ExplicitDeny: "A Deny statement matched. Deny always wins.",
  ImplicitDeny: "No statement allows this request.",
  SessionPolicyDenied: "The session policy does not allow this request.",
  Root: "The root user is allowed everything.",
};

export function Simulator() {
  const [user, setUser] = useState("");
  const [action, setAction] = useState("s3:GetObject");
  const [resource, setResource] = useState("arn:noglobe:s3:::my-bucket/path/file.txt");
  const [result, setResult] = useState<Simulation | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);

  async function submit(e: FormEvent) {
    e.preventDefault();
    setBusy(true);
    setError(null);
    setResult(null);
    try {
      setResult(await api.simulate(user.trim(), action.trim(), resource.trim()));
    } catch (err) {
      setError(errorText(err));
    } finally {
      setBusy(false);
    }
  }

  return (
    <div className="grid grid--2">
      <Card title="Request" icon={<Icon.Search />}>
        <p className="muted small">Check whether a user may perform an action on a resource, and which policy statement decides it.</p>
        <form onSubmit={submit} className="stack">
          <Field label="User" required value={user} onChange={(e) => setUser(e.target.value)} placeholder="alice" />
          <Field label="Action" required value={action} onChange={(e) => setAction(e.target.value)} list="sim-actions" className="mono" />
          <datalist id="sim-actions">
            {ACTIONS.map((a) => (
              <option key={a} value={a} />
            ))}
          </datalist>
          <Field label="Resource (ARN)" required value={resource} onChange={(e) => setResource(e.target.value)} className="mono" />
          <Button type="submit" busy={busy} icon={<Icon.ShieldCheck />}>
            Simulate
          </Button>
        </form>
      </Card>
      <Card title="Decision" icon={<Icon.Success />}>
        {error ? <Alert>{error}</Alert> : null}
        {!result && !error ? <Empty icon={<Icon.ShieldCheck />}>Run a simulation to see the decision.</Empty> : null}
        {result ? (
          <div className="stack">
            <Result tone={result.allowed ? "success" : "danger"} title={result.allowed ? "Allowed" : "Denied"}>
              {REASONS[result.reason] ?? result.reason}
            </Result>
            {result.matched.length ? (
              <Table
                head={["Policy", "Statement", "Effect"]}
                rows={result.matched.map((m, i) => ({
                  key: String(i),
                  cells: [m.policy, m.sid ?? `#${m.statement + 1}`, <Badge tone={m.effect === "Allow" ? "success" : "danger"}>{m.effect}</Badge>],
                }))}
              />
            ) : null}
          </div>
        ) : null}
      </Card>
    </div>
  );
}
