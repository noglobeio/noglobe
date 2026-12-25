import { useState } from "react";
import { iam, type Session } from "../../api";
import { useData } from "../../hooks";
import { Icon } from "../../icons";
import { Button, Card, Loader } from "../../ui";
import { CreateKeyModal, KeyTable } from "./shared";

/** The signed-in user's own S3 access keys. */
export function MyKeys({ session }: { session: Session }) {
  const keys = useData(() => iam.keys(session.user), [session.user]);
  const [creating, setCreating] = useState(false);
  return (
    <div className="stack stack--lg">
      <Card
        title="My access keys"
        icon={<Icon.AccessKeys />}
        actions={
          <Button size="sm" icon={<Icon.Add />} onClick={() => setCreating(true)}>
            Create access key
          </Button>
        }
      >
        <div className="stack">
          <p className="muted small">Access keys sign S3 API requests from tools like the AWS CLI, rclone or SDKs. Up to two personal keys; service accounts have their own, narrower policy.</p>
          <Loader data={keys.data} error={keys.error}>
            {(k) => <KeyTable keys={k} onChanged={() => void keys.reload()} />}
          </Loader>
        </div>
      </Card>
      <CreateKeyModal user={session.user} open={creating} onClose={() => setCreating(false)} onCreated={() => void keys.reload()} />
    </div>
  );
}
