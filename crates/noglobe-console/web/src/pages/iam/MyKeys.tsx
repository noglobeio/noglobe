import { useEffect, useState } from "react";
import { iam, type Session } from "../../api";
import { useCan } from "../../can";
import { useData } from "../../hooks";
import { Icon } from "../../icons";
import { takeHash } from "../../router";
import { Button, Card, Loader } from "../../ui";
import { CreateKeyModal, KeyTable } from "./shared";

/** The signed-in user's own S3 access keys. */
export function MyKeys({ session }: { session: Session }) {
  const keys = useData(() => iam.keys(session.user), [session.user]);
  const [creating, setCreating] = useState(false);
  useEffect(() => {
    if (takeHash("create")) setCreating(true);
  }, []);
  const can = useCan();
  const may = can("iam:CreateAccessKey") || can("iam:CreateServiceAccount");
  return (
    <div className="stack stack--lg">
      <Card
        title="My access keys"
        icon={<Icon.AccessKeys />}
        actions={
          may ? (
            <Button size="sm" icon={<Icon.Add />} onClick={() => setCreating(true)}>
              Create access key
            </Button>
          ) : null
        }
      >
        <div className="stack">
          <p className="muted small">Access keys sign S3 API requests from tools like the AWS CLI, rclone or SDKs. Up to two personal keys; service accounts have their own, narrower policy.{may ? "" : " Your policies do not let you create keys: ask an administrator for one."}</p>
          <Loader data={keys.data} error={keys.error}>
            {(k) => <KeyTable keys={k} onChanged={() => void keys.reload()} />}
          </Loader>
        </div>
      </Card>
      <CreateKeyModal user={session.user} open={creating} onClose={() => setCreating(false)} onCreated={() => void keys.reload()} />
    </div>
  );
}
