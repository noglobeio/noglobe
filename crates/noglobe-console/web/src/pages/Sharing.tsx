// Objects for people without an account: links that end by themselves, and
// objects, folders or buckets that are public.

import { useState } from "react";
import { buckets, type BucketDetail, type PublicPath, type ShareLink } from "../api";
import { count, dateTime, relative } from "../format";
import { useAction, useData } from "../hooks";
import { Icon } from "../icons";
import { Alert, Badge, Button, Card, Checkbox, ConfirmDialog, CopyButton, Empty, Field, Loader, Modal, Select, SettingRow, Table } from "../ui";

const HOUR = 3600;
const DAY = 24 * HOUR;
const LIFETIMES = [
  { value: String(HOUR), label: "1 hour" },
  { value: String(DAY), label: "1 day" },
  { value: String(7 * DAY), label: "7 days" },
  { value: String(30 * DAY), label: "30 days" },
  { value: "days", label: "Another number of days" },
];

const full = (base: string | null, address: string) => (base ?? window.location.origin).replace(/\/+$/, "") + address;
const fileName = (key: string) => key.slice(key.lastIndexOf("/") + 1) || key;

/** How a public path is called in the interface. */
const describe = (path: string) => (path === "" ? "The whole bucket" : path.endsWith("/") ? `Folder ${path}` : path);

/** An address that only this computer can open is of no use to others. */
function LocalNote({ base }: { base: string | null }) {
  const host = new URL(base ?? window.location.origin).hostname;
  if (host !== "localhost" && host !== "[::1]" && !host.startsWith("127.")) return null;
  return (
    <Alert tone="info">
      Addresses with {host} open on this computer only. Set <code>public_url</code> in the <code>[s3]</code> section to the address others use.
    </Alert>
  );
}

function Address({ label, value }: { label: string; value: string }) {
  return (
    <div className="address">
      <Field label={label} readOnly className="mono" value={value} onFocus={(e) => e.target.select()} />
      <CopyButton value={value} label={`Copy ${label.toLowerCase()}`} text="Copy" />
    </div>
  );
}

/** Share one object. */
export function ShareDialog({ bucket, objectKey, onClose, onChanged }: { bucket: BucketDetail; objectKey: string; onClose: () => void; onChanged: () => void }) {
  const name = bucket.name;
  const info = useData(() => buckets.object(name, objectKey), [name, objectKey]);
  const shared = useData(() => buckets.sharing(name, objectKey), [name, objectKey]);
  const [lifetime, setLifetime] = useState(String(7 * DAY));
  const [days, setDays] = useState("90");
  const [download, setDownload] = useState(false);
  const [made, setMade] = useState<ShareLink | null>(null);
  const [publishing, setPublishing] = useState(false);
  const act = useAction();
  const seconds = lifetime === "days" ? Math.round(Number(days) * DAY) : Number(lifetime);
  const valid = seconds >= DAY / 24 && seconds <= 366 * DAY;

  const create = () =>
    void act.run(async () => setMade(await buckets.createLink(name, { key: objectKey, seconds, download }))).then((ok) => ok && void shared.reload());
  const publish = (on: boolean) =>
    void act.run(() => buckets.setPublic(name, objectKey, on)).then((ok) => {
      setPublishing(false);
      if (!ok) return;
      void info.reload();
      onChanged();
    });

  return (
    <Modal open wide title={`Share ${fileName(objectKey)}`} onClose={onClose} footer={<Button onClick={onClose}>Done</Button>}>
      <Loader data={info.data && shared.data ? { o: info.data, s: shared.data } : null} error={info.error ?? shared.error}>
        {({ o, s }) => {
          const others = s.links.filter((l) => l.id !== made?.id);
          return (
            <div className="stack stack--lg">
              {act.error ? <Alert>{act.error}</Alert> : null}
              <LocalNote base={s.base} />
              {o.customer_key ? (
                <Alert tone="info">This object is encrypted with a key that only its owner has, so it cannot be shared.</Alert>
              ) : (
                <section className="stack">
                  <div>
                    <h3 className="subhead">Link that ends by itself</h3>
                    <p className="muted small">Whoever has the link can read this file, without an account. You can end it at any time.</p>
                  </div>
                  <div className="form-row">
                    <Select label="Works for" value={lifetime} onChange={setLifetime} options={LIFETIMES} />
                    {lifetime === "days" ? <Field label="Days" type="number" min={1} max={366} value={days} onChange={(e) => setDays(e.target.value)} /> : null}
                    <Button icon={<Icon.Add />} busy={act.busy} disabled={!valid} onClick={create}>
                      Create link
                    </Button>
                  </div>
                  <Checkbox label="Save the file instead of showing it in the browser" checked={download} onChange={setDownload} />
                  {made?.address ? (
                    <div className="stack stack--sm">
                      <Address label="New link" value={full(s.base, made.address)} />
                      <p className="muted small">{`Works until ${dateTime(made.expires_at)}.`}</p>
                    </div>
                  ) : null}
                </section>
              )}
              {others.length ? (
                <section className="stack">
                  <h3 className="subhead">{made ? "Other links to this file" : "Links to this file"}</h3>
                  <Links bucket={name} base={s.base} links={others} onChanged={() => void shared.reload()} />
                </section>
              ) : null}
              <section className="stack">
                <SettingRow
                  icon={o.public_by === null ? <Icon.Lock /> : <Icon.Unlock />}
                  title={o.public_by === null ? "Private" : "Public"}
                  state={o.public_by === null ? null : <Badge tone="warning">Anyone can read it</Badge>}
                  hint={
                    o.public_by === null
                      ? "Only people your policies allow, and those with a link."
                      : o.public_by === objectKey
                        ? "Anyone who knows the address can read this file, for as long as it is public."
                        : o.public_by === ""
                          ? "The whole bucket is public. Change that in the Sharing tab of the bucket."
                          : `The folder ${o.public_by} is public. Change that in the Sharing tab of the bucket.`
                  }
                  action={
                    o.public_by === objectKey && o.may_publish ? (
                      <Button variant="secondary" size="sm" icon={<Icon.Lock />} busy={act.busy} onClick={() => publish(false)}>
                        Make private
                      </Button>
                    ) : o.public_by === null && o.may_publish && !o.customer_key && !publishing ? (
                      <Button variant="secondary" size="sm" icon={<Icon.Unlock />} onClick={() => setPublishing(true)}>
                        Make public
                      </Button>
                    ) : null
                  }
                />
                {publishing ? (
                  <Alert tone="warning">
                    <div className="stack stack--sm">
                      <span>Anyone on the network of this server can read the file from now on, also when it is replaced by a newer one of the same name.</span>
                      <div className="row">
                        <Button size="sm" busy={act.busy} onClick={() => publish(true)}>
                          Yes, make public
                        </Button>
                        <Button variant="ghost" size="sm" onClick={() => setPublishing(false)}>
                          Cancel
                        </Button>
                      </div>
                    </div>
                  </Alert>
                ) : null}
                {o.public_by !== null ? <Address label="Public address" value={full(s.base, o.address)} /> : null}
              </section>
            </div>
          );
        }}
      </Loader>
    </Modal>
  );
}

function Links({ bucket, base, links, withKey, onChanged }: { bucket: string; base: string | null; links: ShareLink[]; withKey?: boolean; onChanged: () => void }) {
  const [ending, setEnding] = useState<ShareLink | null>(null);
  const act = useAction();
  return (
    <>
      <Table
        head={[...(withKey ? ["Object"] : []), "Created", "Ends", "Opens", ""]}
        rows={links.map((l) => ({
          key: l.id,
          cells: [
            ...(withKey ? [<code className="mono wrap">{l.key}</code>] : []),
            <span title={dateTime(l.created_at)}>{`${relative(l.created_at)} by ${l.by}`}</span>,
            <span title={dateTime(l.expires_at)}>{relative(l.expires_at)}</span>,
            l.download ? "As a download" : "In the browser",
            <div className="row row--end">
              {l.address ? <CopyButton value={full(base, l.address)} label="Copy link" /> : null}
              <Button variant="ghost" size="sm" iconOnly label={`End link to ${fileName(l.key)}`} icon={<Icon.Delete />} onClick={() => setEnding(l)} />
            </div>,
          ],
        }))}
      />
      <ConfirmDialog
        open={ending !== null}
        title="End this link"
        actionLabel="End link"
        busy={act.busy}
        error={act.error}
        onClose={() => {
          setEnding(null);
          act.setError(null);
        }}
        onConfirm={() =>
          void act.run(() => buckets.endLink(bucket, ending!.id)).then((ok) => {
            if (!ok) return;
            setEnding(null);
            onChanged();
          })
        }
      >
        Whoever has it cannot open {ending ? fileName(ending.key) : "the file"} with it any more.
      </ConfirmDialog>
    </>
  );
}

/** Asks before a folder or a bucket is opened to everybody. */
export function PublishDialog({ bucket, path, onClose, onDone }: { bucket: string; path: string; onClose: () => void; onDone: () => void }) {
  const act = useAction();
  return (
    <ConfirmDialog
      open
      title={path ? "Make this folder public" : "Make the whole bucket public"}
      actionLabel="Make public"
      typeToConfirm={bucket}
      busy={act.busy}
      error={act.error}
      onClose={onClose}
      onConfirm={() => void act.run(() => buckets.setPublic(bucket, path, true)).then((ok) => ok && onDone())}
    >
      Anyone who can reach this server can read every file in {path ? <code>{path}</code> : <code>{bucket}</code>} whose name they know, without an account. That includes files added later. They cannot list, change or delete anything.
    </ConfirmDialog>
  );
}

/** Everything of a bucket that is open to others. */
export function SharingTab({ bucket, onChanged }: { bucket: BucketDetail; onChanged: () => void }) {
  const { data, error, reload } = useData(() => buckets.sharing(bucket.name), [bucket.name]);
  const [publishing, setPublishing] = useState(false);
  const [closing, setClosing] = useState<PublicPath | null>(null);
  const act = useAction();
  function changed() {
    void reload();
    onChanged();
  }
  return (
    <Loader data={data} error={error}>
      {(s) => {
        const all = s.public.some((p) => p.path === "");
        return (
          <div className="stack stack--lg">
            {s.enabled ? <LocalNote base={s.base} /> : <Alert tone="info">Sharing is switched off in the configuration of this server. Nothing below can be opened.</Alert>}
            <Card
              flush
              title="Public"
              icon={<Icon.Unlock />}
              actions={
                s.enabled && s.can_publish_all && !all ? (
                  <Button variant="secondary" size="sm" icon={<Icon.Unlock />} onClick={() => setPublishing(true)}>
                    Make bucket public
                  </Button>
                ) : null
              }
            >
              {s.public.length ? (
                <Table
                  head={["What", "Since", ""]}
                  rows={s.public.map((p) => ({
                    key: p.path,
                    cells: [
                      <div className="row">
                        <span>{describe(p.path)}</span>
                        {p.path === "" ? <Badge tone="warning">Everything</Badge> : null}
                      </div>,
                      <span title={dateTime(p.at)}>{`${relative(p.at)} by ${p.by}`}</span>,
                      <div className="row row--end">
                        <CopyButton value={full(s.base, p.address)} label={`Copy address of ${describe(p.path)}`} />
                        <Button variant="ghost" size="sm" icon={<Icon.Lock />} onClick={() => setClosing(p)}>
                          Make private
                        </Button>
                      </div>,
                    ],
                  }))}
                />
              ) : (
                <Empty icon={<Icon.Lock />}>Nothing in this bucket is public. Files are made public with their Share button, folders by selecting them.</Empty>
              )}
            </Card>
            <Card flush title={s.links.length ? `Links (${count(s.links.length)})` : "Links"} icon={<Icon.ExternalLink />}>
              {s.links.length ? <Links withKey bucket={bucket.name} base={s.base} links={s.links} onChanged={() => void reload()} /> : <Empty icon={<Icon.ExternalLink />}>There are no links. Create one with the Share button of a file.</Empty>}
            </Card>
            {publishing ? (
              <PublishDialog
                bucket={bucket.name}
                path=""
                onClose={() => setPublishing(false)}
                onDone={() => {
                  setPublishing(false);
                  changed();
                }}
              />
            ) : null}
            <ConfirmDialog
              open={closing !== null}
              title="Make private"
              actionLabel="Make private"
              busy={act.busy}
              error={act.error}
              onClose={() => {
                setClosing(null);
                act.setError(null);
              }}
              onConfirm={() =>
                void act.run(() => buckets.setPublic(bucket.name, closing!.path, false)).then((ok) => {
                  if (!ok) return;
                  setClosing(null);
                  changed();
                })
              }
            >
              Web pages and people that use the public address cannot read it any more. Links and other public entries stay as they are.
            </ConfirmDialog>
          </div>
        );
      }}
    </Loader>
  );
}
