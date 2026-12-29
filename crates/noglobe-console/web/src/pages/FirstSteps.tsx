import { useState } from "react";
import { buckets, iam } from "../api";
import { useCan } from "../can";
import { useData } from "../hooks";
import { Icon } from "../icons";
import { navigate } from "../router";
import { Button, Card } from "../ui";

const HIDDEN = "noglobe-first-steps-hidden";

/** From an empty server to a stored file and an access key. Goes away when all is done. */
export function FirstSteps({ user }: { user: string }) {
  const can = useCan();
  const [hidden, setHidden] = useState(() => localStorage.getItem(HIDDEN) !== null);
  const { data } = useData(async () => {
    if (hidden) return null;
    const [b, keys] = await Promise.all([buckets.list(), iam.keys(user)]);
    return { ...b, keys: keys.length };
  }, [user, hidden]);
  if (hidden || !data) return null;

  const first = data.buckets[0];
  const steps = [
    {
      title: "Create a bucket",
      text: "A bucket holds your files, like a top-level folder with its own rules.",
      done: data.buckets.length > 0,
      action: "Create bucket",
      to: "/buckets#create",
      may: data.can_create,
    },
    {
      title: "Store a file",
      text: "Open the bucket and drop a file into it. You can then share it with a link that ends by itself.",
      done: data.buckets.some((b) => b.objects > 0),
      action: "Open bucket",
      to: first ? `/buckets/${encodeURIComponent(first.name)}` : null,
      may: true,
    },
    {
      title: "Create an access key",
      text: "Applications and tools like the AWS CLI or rclone sign in with a key instead of your password.",
      done: data.keys > 0,
      action: "Create access key",
      to: "/access-keys#create",
      may: can("iam:CreateAccessKey"),
    },
  ].filter((s) => s.done || s.may);
  const next = steps.findIndex((s) => !s.done);
  if (next < 0) return null;

  return (
    <Card
      title="First steps"
      icon={<Icon.Overview />}
      actions={
        <Button
          size="sm"
          variant="ghost"
          onClick={() => {
            localStorage.setItem(HIDDEN, "1");
            setHidden(true);
          }}
        >
          Hide
        </Button>
      }
    >
      <ol className="first-steps">
        {steps.map((s, i) => (
          <li key={s.title} className={s.done ? "first-steps__item first-steps__item--done" : "first-steps__item"}>
            <span className="first-steps__mark" role="img" aria-label={s.done ? "Done" : `Step ${i + 1}`}>
              {s.done ? <Icon.Success /> : i + 1}
            </span>
            <div className="first-steps__body">
              <h3 className="first-steps__title">{s.title}</h3>
              {s.done ? null : <p className="muted small">{s.text}</p>}
            </div>
            {!s.done && s.to ? (
              <Button size="sm" variant={i === next ? "primary" : "secondary"} onClick={() => navigate(s.to!)}>
                {s.action}
              </Button>
            ) : null}
          </li>
        ))}
      </ol>
    </Card>
  );
}
