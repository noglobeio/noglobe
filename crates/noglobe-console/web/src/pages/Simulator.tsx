import { useState, type FormEvent } from "react";
import { api, errorText, iam, type Simulation } from "../api";
import { useCan } from "../can";
import { useData } from "../hooks";
import { Icon } from "../icons";
import { Alert, Badge, Button, Card, Combobox, Empty, Result, Table } from "../ui";

const REASONS: Record<string, string> = {
  Allowed: "An Allow statement matched and no Deny did.",
  ExplicitDeny: "A Deny statement matched. Deny always wins.",
  ImplicitDeny: "No statement allows this request.",
  SessionPolicyDenied: "The session policy does not allow this request.",
  Root: "The root user is allowed everything.",
};

/** Forms of a resource that fit to an action. */
const resourcesFor = (action: string) =>
  action.startsWith("s3:")
    ? ["arn:noglobe:s3:::my-bucket/path/file.txt", "arn:noglobe:s3:::my-bucket", "*"]
    : action.startsWith("iam:")
      ? ["arn:noglobe:iam:::user/alice", "arn:noglobe:iam:::group/team", "arn:noglobe:iam:::policy/MyPolicy", "*"]
      : ["arn:noglobe:admin:::cluster", "arn:noglobe:admin:::console", "*"];

export function Simulator() {
  const [user, setUser] = useState("");
  const [action, setAction] = useState("s3:GetObject");
  const [resource, setResource] = useState("arn:noglobe:s3:::my-bucket/path/file.txt");
  const [result, setResult] = useState<Simulation | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const can = useCan();
  const catalogue = useData(() => iam.policyCatalogue(), []);
  const users = useData(async () => (can("iam:ListUsers") ? (await iam.users()).map((u) => u.name) : []), []);
  const actions = (catalogue.data?.services ?? []).flatMap((s) => s.actions.map((a) => `${s.name}:${a}`));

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
          <Combobox label="User" required value={user} onChange={setUser} options={users.data ?? []} placeholder="alice" />
          <Combobox label="Action" required value={action} onChange={setAction} options={actions} className="mono" placeholder="s3:GetObject" />
          <Combobox label="Resource (ARN)" required value={resource} onChange={setResource} options={resourcesFor(action)} className="mono" />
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
