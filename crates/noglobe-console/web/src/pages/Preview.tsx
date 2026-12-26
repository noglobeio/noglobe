// Object panel: preview on top, properties below, arrows to move through the
// folder. The server decides what may be shown and as which type.

import { useEffect, useState, type ReactNode } from "react";
import { buckets, type BucketDetail, type ObjectEntry, type ObjectInfo, type PreviewKind } from "../api";
import { bytes, count, dateTime } from "../format";
import { useAction, useData } from "../hooks";
import { Icon } from "../icons";
import { Alert, Button, CopyButton, DownloadLink, Drawer, KeyValue, Loader, Spinner, TagEditor } from "../ui";
import { Versions } from "./Versions";

const TEXT_LIMIT = 256 * 1024;

const ICONS: Record<PreviewKind, (p: { className?: string }) => ReactNode> = {
  image: Icon.FileImage,
  video: Icon.FileVideo,
  audio: Icon.FileAudio,
  pdf: Icon.FilePdf,
  text: Icon.FileText,
};

export function FileIcon({ kind, className }: { kind: PreviewKind | null; className?: string }) {
  const I = kind ? ICONS[kind] : Icon.Objects;
  return <I className={className} />;
}

export function ObjectPanel({ bucket, objects, open, onOpen, onClose, onChanged, onShare }: { bucket: BucketDetail; objects: ObjectEntry[]; open: ObjectEntry; onOpen: (o: ObjectEntry) => void; onClose: () => void; onChanged: () => void; onShare?: (key: string) => void }) {
  const { data, error } = useData(() => buckets.object(bucket.name, open.key), [bucket.name, open.key]);
  const i = objects.findIndex((o) => o.key === open.key);
  const prev = objects[i - 1];
  const next = objects[i + 1];

  useEffect(() => {
    const on = (e: KeyboardEvent) => {
      // Arrow keys belong to the player or text while one is focused.
      if (e.target instanceof HTMLElement && e.target.closest("video, audio, pre, iframe")) return;
      if (e.key === "ArrowLeft" && prev) onOpen(prev);
      if (e.key === "ArrowRight" && next) onOpen(next);
    };
    document.addEventListener("keydown", on);
    return () => document.removeEventListener("keydown", on);
  });

  return (
    <Drawer
      icon={<FileIcon kind={open.preview} />}
      title={open.key.slice(open.key.lastIndexOf("/") + 1) || open.key}
      meta={`${bytes(open.size)} · ${i + 1} of ${count(objects.length)}`}
      onClose={onClose}
      actions={
        <>
          <Button variant="ghost" size="sm" iconOnly label="Previous object" disabled={!prev} icon={<Icon.ChevronLeft />} onClick={() => prev && onOpen(prev)} />
          <Button variant="ghost" size="sm" iconOnly label="Next object" disabled={!next} icon={<Icon.ChevronRight />} onClick={() => next && onOpen(next)} />
          {onShare ? <Button variant="ghost" size="sm" iconOnly label="Share" icon={<Icon.ExternalLink />} onClick={() => onShare(open.key)} /> : null}
          {bucket.can.download ? <DownloadLink url={buckets.downloadUrl(bucket.name, open.key)} label="Download" /> : null}
        </>
      }
    >
      {bucket.can.download ? <Preview key={open.key} bucket={bucket.name} o={open} /> : null}
      <Loader data={data} error={error}>
        {(o) => (
          <>
            {o.customer_key ? <Alert tone="info">This object is encrypted with a key that only its owner has. The console cannot show or download it.</Alert> : null}
            <Properties o={o} />
            {o.tags && (o.may_tag || Object.keys(o.tags).length) ? <ObjectTags key={o.key} bucket={bucket.name} o={o} /> : null}
          </>
        )}
      </Loader>
      {bucket.versioning !== "off" && bucket.can.list_versions ? <Versions bucket={bucket} objectKey={open.key} onChanged={onChanged} /> : null}
    </Drawer>
  );
}

function ObjectTags({ bucket, o }: { bucket: string; o: ObjectInfo }) {
  const [tags, setTags] = useState(o.tags ?? {});
  const act = useAction();
  if (!o.may_tag)
    return (
      <div className="stack">
        <h3 className="subhead">Tags</h3>
        <KeyValue items={Object.entries(tags)} />
      </div>
    );
  return (
    <div className="stack">
      <h3 className="subhead">Tags</h3>
      {act.error ? <Alert>{act.error}</Alert> : null}
      <TagEditor
        label="Add tag"
        tags={tags}
        onChange={(t) => {
          const old = tags;
          setTags(t);
          void act.run(() => buckets.setObjectTags(bucket, o.key, t)).then((ok) => ok || setTags(old));
        }}
      />
    </div>
  );
}

function Properties({ o }: { o: ObjectInfo }) {
  const extra = [...Object.entries(o.headers), ...Object.entries(o.metadata).map(([k, v]) => [`x-amz-meta-${k}`, v] as const)];
  return (
    <div className="stack stack--lg">
      <KeyValue
        items={[
          ["Key", <><code>{o.key}</code><CopyButton value={o.key} label="Copy key" /></>],
          ["Size", `${bytes(o.size)} (${count(o.size)} bytes)`],
          ["Modified", dateTime(o.modified)],
          ["Kept", o.expires_at === null ? "Until it is deleted" : `Until ${dateTime(o.expires_at)}, then it is deleted`],
          ["Type", o.content_type ?? "Not set"],
          ["Access", o.public_by === null ? "Private" : o.public_by === o.key ? "Public" : o.public_by === "" ? "Public, like the whole bucket" : `Public, like the folder ${o.public_by}`],
          ["Encryption", o.customer_key ? "AES-256-GCM on disk, with a key of the client" : o.encrypted ? "AES-256-GCM on disk" : "Not encrypted on disk"],
          ["ETag", <code>{o.etag}</code>],
          ...o.checksums.map((c): [string, ReactNode] => [`Checksum ${c.algorithm}`, <code>{c.value}</code>]),
        ]}
      />
      {extra.length ? (
        <div className="stack">
          <h3 className="subhead">Metadata</h3>
          <KeyValue items={extra.map(([k, v]): [string, ReactNode] => [k, v])} />
        </div>
      ) : null}
    </div>
  );
}

function Preview({ bucket, o }: { bucket: string; o: ObjectEntry }) {
  const [state, setState] = useState<"loading" | "ready" | "failed">("loading");
  const url = buckets.previewUrl(bucket, o.key);
  const name = o.key.slice(o.key.lastIndexOf("/") + 1);
  const ready = () => setState("ready");
  const failed = () => setState("failed");
  if (o.size === 0 || !o.preview) return <NoPreview kind={o.preview} text={o.size === 0 ? "This object is empty." : "No preview for this type of file."} />;
  if (state === "failed") return <NoPreview kind={o.preview} text="The file could not be shown. It may be damaged or use an unsupported format." />;
  switch (o.preview) {
    case "image":
      return (
        <figure className="stage stage--image">
          {state === "loading" ? <Spinner large /> : null}
          <img src={url} alt={name} hidden={state === "loading"} onLoad={ready} onError={failed} />
        </figure>
      );
    case "video":
      return (
        <figure className="stage">
          <video src={url} controls preload="metadata" onError={failed} aria-label={name} />
        </figure>
      );
    case "audio":
      return (
        <figure className="stage stage--audio">
          <Icon.FileAudio />
          <audio src={url} controls preload="metadata" onError={failed} aria-label={name} />
        </figure>
      );
    case "pdf":
      return <iframe className="stage stage--pdf" src={url} title={name} />;
    case "text":
      return <TextPreview bucket={bucket} o={o} />;
  }
}

function NoPreview({ kind, text }: { kind: PreviewKind | null; text: string }) {
  return (
    <div className="stage stage--none">
      <FileIcon kind={kind} />
      <p>{text}</p>
    </div>
  );
}

function TextPreview({ bucket, o }: { bucket: string; o: ObjectEntry }) {
  const { data, error } = useData(async () => {
    const text = await buckets.previewText(bucket, o.key, TEXT_LIMIT);
    if (o.size <= TEXT_LIMIT && /\.json$/i.test(o.key)) {
      try {
        return JSON.stringify(JSON.parse(text), null, 2);
      } catch {
        // Not valid JSON: show it as it is.
      }
    }
    return text;
  }, [bucket, o.key]);
  if (error) return <Alert>{error}</Alert>;
  if (data === null)
    return (
      <div className="stage">
        <Spinner large />
      </div>
    );
  const lines = data.replace(/\n$/, "").split("\n").length;
  return (
    <div className="stack stack--sm">
      <div className="code-view">
        <pre className="code-view__lines" aria-hidden="true">
          {Array.from({ length: lines }, (_, n) => n + 1).join("\n")}
        </pre>
        <pre className="code-view__text" tabIndex={0}>
          {data}
        </pre>
      </div>
      {o.size > TEXT_LIMIT ? <p className="muted small">{`First ${bytes(TEXT_LIMIT)} of ${bytes(o.size)}. Download the object to see all of it.`}</p> : null}
    </div>
  );
}
