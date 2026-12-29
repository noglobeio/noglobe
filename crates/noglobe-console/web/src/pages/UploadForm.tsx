// Makes an HTML form with which people without an account can send files into
// one folder. The form has a key of its own that can do nothing else.

import { useMemo, useState } from "react";
import { buckets, iam, type BucketDetail } from "../api";
import { dateTime } from "../format";
import { useAction, useData } from "../hooks";
import { Icon } from "../icons";
import { Alert, Button, CopyButton, Field, LifetimeSelect, Link, Modal, Select } from "../ui";
import { canSign, folderOf, isWebAddress, uploadForm } from "../uploadForm";

const DAY = 86_400;
const MIB = 1024 * 1024;
/** An encrypted bucket holds an upload in memory, up to 64 MiB. */
const SIZES = [
  [10, "10 MiB"],
  [64, "64 MiB"],
  [1024, "1 GiB"],
  [10_240, "10 GiB"],
] as const;

export function UploadFormDialog({ bucket, user, onClose }: { bucket: BucketDetail; user: string; onClose: () => void }) {
  const [folder, setFolder] = useState("uploads/");
  const [size, setSize] = useState("64");
  const [seconds, setSeconds] = useState<number | null>(30 * DAY);
  const [next, setNext] = useState("");
  const [made, setMade] = useState<{ html: string; expires: number; keyId: string } | null>(null);
  const shared = useData(() => (bucket.sharing ? buckets.sharing(bucket.name) : Promise.resolve(null)), [bucket.name]);
  const act = useAction();
  const endpoint = useMemo(() => (shared.data?.base ?? window.location.origin).replace(/\/+$/, ""), [shared.data]);

  const path = folderOf(folder);
  const page = next.trim();
  const pageOk = !page || isWebAddress(page);
  const ready = canSign() && (!bucket.sharing || shared.data !== null || shared.error !== null) && path !== null && pageOk && !!seconds;

  const create = () =>
    void act.run(async () => {
      if (path === null || !seconds) return;
      const key = await iam.createKey(user, {
        description: `Upload form: ${bucket.name}/${path}`.slice(0, 256),
        expires_in_days: Math.ceil(seconds / DAY),
        policy: JSON.stringify({ Version: "2012-10-17", Statement: [{ Effect: "Allow", Action: "s3:PutObject", Resource: `arn:aws:s3:::${bucket.name}/${path}*` }] }),
      });
      const expires = Date.now() + seconds * 1000;
      try {
        const html = await uploadForm({ endpoint, region: bucket.region, bucket: bucket.name, folder: path, maxBytes: Number(size) * MIB, expires, next: page || undefined }, key);
        setMade({ html, expires, keyId: key.access_key_id });
      } catch (e) {
        // No form, so its key must not stay behind.
        await iam.deleteKey(key.access_key_id);
        throw e;
      }
    });

  if (made)
    return (
      <Modal open wide title="The upload form is ready" onClose={onClose} footer={<Button onClick={onClose}>Done</Button>}>
        <div className="stack stack--lg">
          <p>Put this into a page of your website. Whoever opens the page can send a file, without an account.</p>
          <div className="stack stack--sm">
            <div className="row row--end">
              <CopyButton value={made.html} label="Copy the form" text="Copy code" />
            </div>
            <pre className="code-sample" tabIndex={0}>{made.html}</pre>
          </div>
          <p className="muted small">
            {`It works until ${dateTime(Math.floor(made.expires / 1000))}. To end it earlier, deactivate the key `}
            <code>{made.keyId}</code>
            {" under "}
            <Link to="/access-keys">My access keys</Link>.
          </p>
        </div>
      </Modal>
    );

  return (
    <Modal
      open
      title={`Upload form for ${bucket.name}`}
      onClose={onClose}
      onSubmit={create}
      footer={
        <>
          <Button variant="secondary" onClick={onClose}>
            Cancel
          </Button>
          <Button type="submit" busy={act.busy} disabled={!ready} icon={<Icon.Upload />}>
            Create form
          </Button>
        </>
      }
    >
      <div className="stack">
        {act.error ? <Alert>{act.error}</Alert> : null}
        {canSign() ? null : <Alert tone="warning">The form is signed in your browser, and browsers allow that only over HTTPS or on localhost. Open the console over HTTPS first.</Alert>}
        <p className="muted small">HTML for your website that lets visitors send files into one folder. They cannot see or delete anything.</p>
        <Field
          label="Folder"
          autoFocus
          maxLength={512}
          value={folder}
          onChange={(e) => setFolder(e.target.value)}
          aria-invalid={path === null}
          hint={
            path === null
              ? "Use a name without * ? $ \\ and without . or .. as a folder."
              : path === ""
                ? "Empty: files go to the top of the bucket. One of the same name is replaced."
                : "A file of the same name in this folder is replaced."
          }
        />
        <Select
          label="Largest file"
          value={size}
          onChange={setSize}
          options={SIZES.filter(([m]) => !bucket.encryption.enabled || m <= 64).map(([m, label]) => ({ value: String(m), label }))}
          hint={bucket.encryption.enabled ? "Forms can send up to 64 MiB into an encrypted bucket." : undefined}
        />
        <LifetimeSelect label="Works for" initial={seconds} onChange={setSeconds} maxDays={366} />
        <Field
          label="Page to show afterwards (optional)"
          type="url"
          value={next}
          placeholder="https://example.com/thank-you"
          onChange={(e) => setNext(e.target.value)}
          aria-invalid={!pageOk}
          hint={pageOk ? undefined : "Use an address that begins with https:// or http://."}
        />
      </div>
    </Modal>
  );
}
