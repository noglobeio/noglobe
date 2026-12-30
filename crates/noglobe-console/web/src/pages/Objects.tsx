// Object browser of one bucket: folders, upload, download, delete.

import { useEffect, useMemo, useRef, useState } from "react";
import { ApiError, buckets, errorText, type BucketDetail, type ObjectEntry } from "../api";
import { bytes, count, dateTime, relative } from "../format";
import { useAction, useData } from "../hooks";
import { Icon } from "../icons";
import { Alert, Art, Badge, Button, Card, Checkbox, ConfirmDialog, DownloadLink, DropZone, Empty, FileButton, KeyValue, LifetimeSelect, Loader, Modal, PathBar, Progress, SearchField, Segmented, Table, TextButton, Tile, Tiles, Toolbar } from "../ui";
import { FileIcon, ObjectPanel } from "./Preview";
import { PublishDialog, ShareDialog } from "./Sharing";

/** Larger images are shown as an icon in the grid, not loaded as thumbnails. */
const THUMB_LIMIT = 4 * 1024 * 1024;

type Entry = ObjectEntry | { prefix: string; public: boolean };
const nameOf = (e: Entry, prefix: string) => ("prefix" in e ? e.prefix : e.key).slice(prefix.length);

export function Browser({ bucket, onChanged }: { bucket: BucketDetail; onChanged: () => void }) {
  const [prefix, setPrefix] = useState("");
  // Beginning of a name in this folder. The server looks for it, because the
  // list here may be only the first page.
  const [q, setQ] = useState("");
  const from = prefix + q;
  // Kept together with its folder: entries of another folder must never be
  // shown (or selected for deletion) under the current path.
  const [listing, setListing] = useState<{ of: string; entries: Entry[] } | null>(null);
  // Folders first; S3 lists them mixed with the objects by name.
  const entries = useMemo(() => (listing?.of === from ? [...listing.entries].sort((a, b) => Number("key" in a) - Number("key" in b)) : null), [listing, from]);
  const [next, setNext] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [picked, setPicked] = useState<string[]>([]);
  const [deleting, setDeleting] = useState(false);
  const [progress, setProgress] = useState<string | null>(null);
  const [open, setOpen] = useState<ObjectEntry | null>(null);
  const [view, setView] = useState(() => (localStorage.getItem("noglobe-view") === "grid" ? "grid" : "list"));
  const [files, setFiles] = useState<File[]>([]);
  const [sharing, setSharing] = useState<string | null>(null);
  const [publishing, setPublishing] = useState<string | null>(null);
  const act = useAction();
  const seq = useRef(0);
  const { can, name } = bucket;

  async function load(p: string, after?: string) {
    const n = ++seq.current;
    try {
      const r = await buckets.objects(name, p, after);
      if (n !== seq.current) return;
      setListing((old) => ({ of: p, entries: after && old?.of === p ? [...old.entries, ...r.entries] : r.entries }));
      setNext(r.next);
      setError(null);
    } catch (e) {
      if (n === seq.current) setError(errorText(e));
    }
  }
  useEffect(() => {
    setPicked([]);
    // Not for every letter while somebody types.
    const t = setTimeout(() => void load(from), q ? 250 : 0);
    return () => clearTimeout(t);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [name, from]);

  function openFolder(p: string) {
    setQ("");
    setPrefix(p);
  }

  function changed() {
    setPicked([]);
    void load(from);
    onChanged();
  }

  async function remove() {
    const ok = await act.run(async () => {
      const keys = picked.filter((k) => !k.endsWith("/") || entries?.some((e) => "key" in e && e.key === k));
      const folders = picked.filter((k) => !keys.includes(k));
      let done = 0;
      if (keys.length) done += (await buckets.deleteKeys(name, keys)).deleted;
      for (const f of folders) {
        for (let more = true; more; ) {
          const r = await buckets.deletePrefix(name, f);
          done += r.deleted;
          more = r.more;
          setProgress(`${count(done)} deleted…`);
        }
      }
    });
    setProgress(null);
    if (ok) setDeleting(false);
    changed();
  }

  const toggle = (id: string, on: boolean) => setPicked((p) => (on ? [...p, id] : p.filter((x) => x !== id)));
  const ids = (entries ?? []).map((e) => ("prefix" in e ? e.prefix : e.key));
  const folders = picked.filter((p) => p.endsWith("/")).length;
  const objects = (entries ?? []).filter((e): e is ObjectEntry => "key" in e);
  const share = bucket.sharing && can.download ? setSharing : undefined;
  // One selected folder that is not public yet.
  const folder = picked.length === 1 ? (entries ?? []).find((e) => "prefix" in e && e.prefix === picked[0] && !e.public) : undefined;

  return (
    <DropZone disabled={!can.upload} onFiles={setFiles} hint={`Drop files to upload to ${prefix || name}`}>
      <div className="stack">
        <Toolbar>
          <PathBar root={name} path={prefix} onOpen={openFolder} />
          <div className="row">
            {folder && "prefix" in folder && bucket.sharing && can.write_policy ? (
              <Button variant="secondary" icon={<Icon.Unlock />} onClick={() => setPublishing(folder.prefix)}>
                Make folder public
              </Button>
            ) : null}
            {picked.length && can.delete_objects ? (
              <Button variant="danger" icon={<Icon.Delete />} onClick={() => setDeleting(true)}>
                {`Delete ${count(picked.length)}`}
              </Button>
            ) : null}
            <Segmented
              hideLabel
              label="View"
              value={view}
              onChange={(v) => {
                localStorage.setItem("noglobe-view", v);
                setView(v);
              }}
              options={[
                { value: "list", label: "List", icon: <Icon.ViewList /> },
                { value: "grid", label: "Grid", icon: <Icon.ViewGrid /> },
              ]}
            />
            <Button variant="secondary" iconOnly label="Refresh" icon={<Icon.Refresh />} onClick={changed} />
            {can.upload ? (
              <FileButton icon={<Icon.Upload />} onFiles={setFiles}>
                Upload files
              </FileButton>
            ) : null}
          </div>
        </Toolbar>
        <Toolbar>
          <SearchField value={q} onChange={setQ} placeholder="Name begins with" />
        </Toolbar>
        {error ? <Alert>{error}</Alert> : null}
        <Card flush>
          <Loader data={error ? [] : entries} error={null}>
            {(list) =>
              list.length ? (
                <>
                  {view === "grid" ? (
                    <Tiles>
                      {list.map((e) => {
                        const id = "prefix" in e ? e.prefix : e.key;
                        const label = nameOf(e, prefix) || id;
                        const thumb = "key" in e && e.preview === "image" && e.size <= THUMB_LIMIT && can.download;
                        return (
                          <Tile
                            key={id}
                            label={label}
                            meta={`${"prefix" in e ? "Folder" : bytes(e.size)}${e.public ? " · Public" : ""}${"key" in e && e.expires_at !== null ? ` · Ends ${relative(e.expires_at)}` : ""}`}
                            image={thumb ? buckets.previewUrl(name, id) : undefined}
                            icon={"prefix" in e ? <Icon.Folder /> : <FileIcon kind={e.preview} />}
                            selected={can.delete_objects ? picked.includes(id) : undefined}
                            onSelect={(on) => toggle(id, on)}
                            onOpen={() => ("prefix" in e ? openFolder(e.prefix) : setOpen(e))}
                          />
                        );
                      })}
                    </Tiles>
                  ) : (
                  <Table
                    head={[...(can.delete_objects ? [<Checkbox hideLabel label="Select all" checked={ids.length > 0 && picked.length === ids.length} onChange={(on) => setPicked(on ? ids : [])} />] : []), "Name", "Size", "Modified", ""]}
                    rows={list.map((e) => {
                      const id = "prefix" in e ? e.prefix : e.key;
                      const label = nameOf(e, prefix) || id;
                      return {
                        key: id,
                        cells: [
                          ...(can.delete_objects ? [<Checkbox hideLabel label={`Select ${label}`} checked={picked.includes(id)} onChange={(on) => toggle(id, on)} />] : []),
                          <div className="row">
                            <TextButton icon={"prefix" in e ? <Icon.Folder /> : <FileIcon kind={e.preview} />} onClick={() => ("prefix" in e ? openFolder(e.prefix) : setOpen(e))}>
                              {label}
                            </TextButton>
                            {e.public ? <Badge tone="warning">Public</Badge> : null}
                            {"key" in e && e.expires_at !== null ? <span title={`Deleted on ${dateTime(e.expires_at)}`}><Badge tone="info">{`Ends ${relative(e.expires_at)}`}</Badge></span> : null}
                          </div>,
                          "prefix" in e ? <span className="muted">Folder</span> : bytes(e.size),
                          "prefix" in e ? <span className="muted">—</span> : <span title={dateTime(e.modified)}>{relative(e.modified)}</span>,
                          "prefix" in e ? (
                            bucket.sharing && can.write_policy && !e.public ? (
                              <div className="row row--end">
                                <Button variant="ghost" size="sm" iconOnly label={`Make ${label} public`} icon={<Icon.Unlock />} onClick={() => setPublishing(e.prefix)} />
                              </div>
                            ) : null
                          ) : !can.download ? null : (
                            <div className="row row--end">
                              {share ? <Button variant="ghost" size="sm" iconOnly label={`Share ${label}`} icon={<Icon.ExternalLink />} onClick={() => share(e.key)} /> : null}
                              <DownloadLink url={buckets.downloadUrl(name, e.key)} label={`Download ${label}`} />
                            </div>
                          ),
                        ],
                      };
                    })}
                  />
                  )}
                  {next ? (
                    <div className="load-more">
                      <Button variant="secondary" size="sm" onClick={() => void load(from, next)}>
                        Load more
                      </Button>
                    </div>
                  ) : null}
                </>
              ) : (
                <div className="empty-art">
                  <Art name="empty-buckets" />
                  <h2 className="subhead">{q ? "Nothing here begins like that" : prefix ? "This folder is empty" : "This bucket is empty"}</h2>
                  <p className="muted">{q ? "Capital and small letters are different. The search looks in this folder only." : can.upload ? "Drop files here, use the Upload button, or send them with any S3 client." : "Nothing has been stored here yet."}</p>
                </div>
              )
            }
          </Loader>
        </Card>
      </div>
      <Uploader bucket={name} prefix={prefix} files={files} onClose={() => setFiles([])} onChanged={changed} />
      {open ? <ObjectPanel bucket={bucket} objects={objects} open={open} onOpen={setOpen} onClose={() => setOpen(null)} onChanged={changed} onShare={share} /> : null}
      {sharing !== null ? <ShareDialog bucket={bucket} objectKey={sharing} onClose={() => setSharing(null)} onChanged={changed} /> : null}
      {publishing !== null ? (
        <PublishDialog
          bucket={name}
          path={publishing}
          onClose={() => setPublishing(null)}
          onDone={() => {
            setPublishing(null);
            changed();
          }}
        />
      ) : null}
      <ConfirmDialog
        open={deleting}
        title={picked.length === 1 ? "Delete this item" : `Delete ${count(picked.length)} items`}
        actionLabel="Delete"
        typeToConfirm={folders ? name : undefined}
        busy={act.busy}
        error={act.error}
        onClose={() => {
          if (act.busy) return;
          setDeleting(false);
          act.setError(null);
        }}
        onConfirm={() => void remove()}
      >
        {folders ? "Everything inside the selected folders is deleted too. " : ""}
        {bucket.versioning === "enabled" ? "They are kept as old versions and can be restored under “Deleted objects”." : "This cannot be undone."}
        {progress ? ` ${progress}` : ""}
      </ConfirmDialog>
    </DropZone>
  );
}

type Job = { file: File; key: string; sent: number; state: "waiting" | "sending" | "done" | "exists" | "failed" | "cancelled"; error?: string };

/** Asks how long to keep the chosen files, uploads one after another and shows the progress. */
function Uploader({ bucket, prefix, files, onClose, onChanged }: { bucket: string; prefix: string; files: File[]; onClose: () => void; onChanged: () => void }) {
  const [jobs, setJobs] = useState<Job[]>([]);
  const [started, setStarted] = useState(false);
  const [keep, setKeep] = useState<number | null>(null);
  const abort = useRef<AbortController | null>(null);
  const update = (i: number, p: Partial<Job>) => setJobs((js) => js.map((j, n) => (n === i ? { ...j, ...p } : j)));

  async function send(list: Job[], indexes: number[], overwrite: boolean) {
    const ctl = new AbortController();
    abort.current = ctl;
    for (const i of indexes) {
      if (ctl.signal.aborted) {
        update(i, { state: "cancelled" });
        continue;
      }
      update(i, { state: "sending", sent: 0, error: undefined });
      try {
        await buckets.upload(bucket, list[i]!.key, list[i]!.file, { keep, overwrite, signal: ctl.signal, onProgress: (sent) => update(i, { sent }) });
        update(i, { state: "done", sent: list[i]!.file.size });
      } catch (e) {
        if (ctl.signal.aborted) update(i, { state: "cancelled" });
        else if (e instanceof ApiError && e.code === "ObjectExists") update(i, { state: "exists" });
        else update(i, { state: "failed", error: errorText(e) });
      }
    }
    abort.current = null;
    onChanged();
  }

  useEffect(() => {
    setStarted(false);
    if (!files.length) return;
    setKeep(null);
    setJobs(files.map((file): Job => ({ file, key: prefix + file.name, sent: 0, state: "waiting" })));
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [files]);

  if (files.length && !started)
    return (
      <Modal
        open
        title={files.length === 1 ? "Upload a file" : `Upload ${count(files.length)} files`}
        onClose={onClose}
        onSubmit={() => {
          setStarted(true);
          void send(jobs, jobs.map((_, i) => i), false);
        }}
        footer={
          <>
            <Button variant="secondary" onClick={onClose}>
              Cancel
            </Button>
            <Button type="submit" icon={<Icon.Upload />} disabled={Number.isNaN(keep) || !jobs.length}>
              Upload
            </Button>
          </>
        }
      >
        <div className="stack">
          <KeyValue
            items={[
              ["To", <code>{`${bucket}/${prefix}`}</code>],
              [files.length === 1 ? "File" : "Files", files.length <= 3 ? files.map((f) => f.name).join(", ") : `${files[0]!.name} and ${count(files.length - 1)} more`],
              ["Size", bytes(files.reduce((n, f) => n + f.size, 0))],
            ]}
          />
          <div className="form-row">
            <LifetimeSelect label="Keep for" initial={null} forever="Until somebody deletes it" onChange={setKeep} maxDays={3650} />
          </div>
          {keep === null ? null : <p className="muted small">The server deletes {files.length === 1 ? "the file" : "the files"} by itself after this time. It cannot be restored then.</p>}
        </div>
      </Modal>
    );

  const running = jobs.some((j) => j.state === "sending" || j.state === "waiting");
  const existing = jobs.flatMap((j, i) => (j.state === "exists" ? [i] : []));
  return (
    <Modal
      open={files.length > 0}
      title={running ? "Uploading…" : "Upload finished"}
      onClose={() => {
        if (!running) onClose();
      }}
      footer={
        running ? (
          <Button variant="secondary" onClick={() => abort.current?.abort()}>
            Cancel upload
          </Button>
        ) : (
          <>
            {existing.length ? (
              <Button variant="secondary" onClick={() => void send(jobs, existing, true)}>
                {existing.length === 1 ? "Replace existing object" : `Replace ${existing.length} existing objects`}
              </Button>
            ) : null}
            <Button onClick={onClose}>Done</Button>
          </>
        )
      }
    >
      <ul className="uploads">
        {jobs.map((j) => (
          <li key={j.key} className="uploads__item">
            <div className="row row--between">
              <span className="wrap">{j.file.name}</span>
              <JobState job={j} />
            </div>
            <Progress label={j.file.name} value={j.state === "done" ? 1 : j.file.size ? j.sent / j.file.size : 0} />
            {j.error ? <p className="muted small">{j.error}</p> : null}
          </li>
        ))}
      </ul>
    </Modal>
  );
}

function JobState({ job: j }: { job: Job }) {
  switch (j.state) {
    case "done":
      return <Badge tone="success">Uploaded</Badge>;
    case "exists":
      return <Badge tone="warning">Already exists</Badge>;
    case "failed":
      return <Badge tone="danger">Failed</Badge>;
    case "cancelled":
      return <Badge tone="neutral">Cancelled</Badge>;
    case "waiting":
      return <span className="muted small">Waiting</span>;
    case "sending":
      return <span className="muted small">{`${bytes(j.sent)} of ${bytes(j.file.size)}`}</span>;
  }
}

/** Multipart uploads that were started but neither completed nor aborted. */
export function Uploads({ bucket, onChanged }: { bucket: string; onChanged: () => void }) {
  const { data, error, reload } = useData(() => buckets.uploads(bucket), [bucket]);
  const act = useAction();
  return (
    <Card flush>
      <Loader data={data} error={error}>
        {(list) => (
          <>
            {act.error ? <Alert>{act.error}</Alert> : null}
            {list.length ? (
              <Table
                head={["Key", "Parts", "Size", "Started", ""]}
                rows={list.map((u) => ({
                  key: u.id,
                  cells: [
                    <code className="mono">{u.key}</code>,
                    count(u.parts),
                    bytes(u.bytes),
                    <span title={dateTime(u.started_at)}>{relative(u.started_at)}</span>,
                    <div className="row row--end">
                      <Button
                        variant="ghost"
                        size="sm"
                        icon={<Icon.Close />}
                        onClick={() =>
                          void act.run(() => buckets.abortUpload(bucket, u.key, u.id)).then(() => {
                            void reload();
                            onChanged();
                          })
                        }
                      >
                        Abort
                      </Button>
                    </div>,
                  ],
                }))}
              />
            ) : (
              <Empty icon={<Icon.Upload />}>No unfinished uploads. Large uploads appear here until they are completed.</Empty>
            )}
          </>
        )}
      </Loader>
    </Card>
  );
}
