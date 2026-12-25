// Visual policy editor. The JSON text stays the single source of truth:
// this component parses it, and every edit writes a new document back.
// Elements it does not know are kept untouched, so switching between the
// JSON and visual views never loses anything.

import { useMemo, useState } from "react";
import type { PolicyCatalogue } from "../../api";
import { Icon } from "../../icons";
import { Alert, Button, Card, Checkbox, Disclosure, Field, ListEditor, SearchField, Segmented, Select } from "../../ui";

type Obj = Record<string, unknown>;
interface Row {
  op: string;
  key: string;
  values: string[];
}

const isObj = (v: unknown): v is Obj => typeof v === "object" && v !== null && !Array.isArray(v);
const list = (v: unknown): string[] => (Array.isArray(v) ? v.map(String) : v === undefined || v === null ? [] : [String(v)]);
const same = (a: string, b: string) => a.toLowerCase() === b.toLowerCase();

/** The document as an object with a statement list, or null if it is not one. */
function parseDoc(text: string): { root: Obj; statements: Obj[] } | null {
  try {
    const root: unknown = JSON.parse(text);
    if (!isObj(root)) return null;
    const raw = root.Statement ?? [];
    const statements = Array.isArray(raw) ? raw : [raw];
    return statements.every(isObj) ? { root, statements } : null;
  } catch {
    return null;
  }
}

/** Replace `from` (or `to`) by `to: value`, keeping the element's position. */
function put(s: Obj, from: string, to: string, value: unknown): Obj {
  const out: Obj = {};
  let done = false;
  for (const [k, v] of Object.entries(s)) {
    if (k === from || k === to) {
      if (!done) out[to] = value;
      done = true;
    } else out[k] = v;
  }
  if (!done) out[to] = value;
  return out;
}

function conditionRows(c: unknown): Row[] {
  if (!isObj(c)) return [];
  return Object.entries(c).flatMap(([op, block]) => (isObj(block) ? Object.entries(block).map(([key, v]) => ({ op, key, values: list(v) })) : []));
}

function withConditions(s: Obj, rows: Row[]): Obj {
  if (!rows.length) {
    const { Condition: _, ...rest } = s;
    return rest;
  }
  const c: Record<string, Record<string, string[]>> = {};
  for (const r of rows) {
    const block = (c[r.op] ??= {});
    block[r.key] = [...new Set([...(block[r.key] ?? []), ...r.values])];
  }
  return put(s, "Condition", "Condition", c);
}

export function PolicyBuilder({ doc, onChange, catalogue, readOnly }: { doc: string; onChange: (doc: string) => void; catalogue: PolicyCatalogue; readOnly?: boolean }) {
  const parsed = useMemo(() => parseDoc(doc), [doc]);
  if (!parsed) return <Alert>The JSON cannot be read as a policy. Fix it in the JSON view first.</Alert>;
  const { root, statements } = parsed;
  const write = (next: Obj[]) => onChange(JSON.stringify(put(root, "Statement", "Statement", next), null, 2));

  return (
    <div className="stack">
      {statements.map((s, i) => (
        <StatementEditor
          key={i}
          index={i}
          value={s}
          catalogue={catalogue}
          readOnly={readOnly}
          onChange={(n) => write(statements.map((x, j) => (j === i ? n : x)))}
          onDuplicate={() => {
            const { Sid: _, ...copy } = s;
            write([...statements.slice(0, i + 1), copy, ...statements.slice(i + 1)]);
          }}
          onRemove={statements.length > 1 ? () => write(statements.filter((_, j) => j !== i)) : undefined}
        />
      ))}
      {readOnly ? null : (
        <div>
          <Button variant="secondary" icon={<Icon.Add />} onClick={() => write([...statements, { Effect: "Allow", Action: [], Resource: [] }])}>
            Add statement
          </Button>
        </div>
      )}
    </div>
  );
}

function StatementEditor({
  index,
  value: s,
  catalogue,
  readOnly,
  onChange,
  onDuplicate,
  onRemove,
}: {
  index: number;
  value: Obj;
  catalogue: PolicyCatalogue;
  readOnly?: boolean;
  onChange: (s: Obj) => void;
  onDuplicate: () => void;
  onRemove?: () => void;
}) {
  const actionKey = "NotAction" in s ? "NotAction" : "Action";
  const resourceKey = "NotResource" in s ? "NotResource" : "Resource";
  const actions = list(s[actionKey]);
  const resources = list(s[resourceKey]);
  const rows = conditionRows(s.Condition);
  const n = index + 1;
  const setRows = (r: Row[]) => onChange(withConditions(s, r));
  const setRow = (i: number, r: Partial<Row>) => setRows(rows.map((x, j) => (j === i ? { ...x, ...r } : x)));

  return (
    <Card
      title={`Statement ${n}`}
      actions={
        readOnly ? null : (
          <div className="row">
            <Button variant="ghost" size="sm" iconOnly label={`Duplicate statement ${n}`} icon={<Icon.Copy />} onClick={onDuplicate} />
            {onRemove ? <Button variant="ghost" size="sm" iconOnly label={`Remove statement ${n}`} icon={<Icon.Delete />} onClick={onRemove} /> : null}
          </div>
        )
      }
    >
      <fieldset className="stack stack--lg plain" disabled={readOnly}>
        <div className="grid grid--pair">
          <Segmented
            label="Effect"
            value={typeof s.Effect === "string" ? s.Effect : ""}
            onChange={(v) => onChange(put(s, "Effect", "Effect", v))}
            options={[
              { value: "Allow", label: "Allow" },
              { value: "Deny", label: "Deny" },
            ]}
          />
          <Field
            label="Name (Sid)"
            value={typeof s.Sid === "string" ? s.Sid : ""}
            placeholder="Optional"
            onChange={(e) => {
              if (e.target.value) onChange("Sid" in s ? put(s, "Sid", "Sid", e.target.value) : { Sid: e.target.value, ...s });
              else {
                const { Sid: _, ...rest } = s;
                onChange(rest);
              }
            }}
          />
        </div>

        <div className="stack stack--md">
          <Segmented
            label="Actions"
            value={actionKey}
            onChange={(k) => onChange(put(s, actionKey, k, actions))}
            options={[
              { value: "Action", label: "Only these" },
              { value: "NotAction", label: "All except these" },
            ]}
          />
          <ListEditor label="Action or pattern" items={actions} placeholder="s3:Get*" empty="No actions selected." onChange={(v) => onChange(put(s, actionKey, actionKey, v))} />
          {readOnly ? null : <ActionPicker catalogue={catalogue} selected={actions} onChange={(v) => onChange(put(s, actionKey, actionKey, v))} />}
        </div>

        <div className="stack stack--md">
          <Segmented
            label="Resources"
            value={resourceKey}
            onChange={(k) => onChange(put(s, resourceKey, k, resources))}
            options={[
              { value: "Resource", label: "Only these" },
              { value: "NotResource", label: "All except these" },
            ]}
          />
          <ListEditor
            label="Resource ARN"
            items={resources}
            placeholder="arn:noglobe:s3:::my-bucket/*"
            empty="No resources selected."
            onChange={(v) => onChange(put(s, resourceKey, resourceKey, v))}
          />
          <p className="muted small">
            A bucket and its objects are separate: use both <code>arn:noglobe:s3:::my-bucket</code> and <code>arn:noglobe:s3:::my-bucket/*</code>. <code>*</code> means everything.
          </p>
        </div>

        <div className="stack stack--md">
          <span className="field__label">Conditions</span>
          {rows.length ? <p className="muted small">All conditions must match. Several values in one condition mean any of them.</p> : <p className="muted small">None: the statement always applies.</p>}
          {rows.map((r, i) => (
            <div key={i} className="stmt-condition">
              <div className="grid grid--pair">
                <Select label="Key" value={catalogue.condition_keys.find((k) => same(k, r.key)) ?? r.key} onChange={(key) => setRow(i, { key })} options={withCurrent(catalogue.condition_keys, r.key)} />
                <Select
                  label="Test"
                  value={r.op}
                  onChange={(op) => setRow(i, { op, values: op === "Bool" || op === "Null" ? ["true"] : r.op === "Bool" || r.op === "Null" ? [] : r.values })}
                  options={withCurrent(catalogue.operators, r.op)}
                />
              </div>
              {r.op === "Bool" || r.op === "Null" ? (
                <Segmented
                  label={r.op === "Null" ? "Key is absent" : "Value"}
                  value={r.values[0] ?? ""}
                  onChange={(v) => setRow(i, { values: [v] })}
                  options={[
                    { value: "true", label: "true" },
                    { value: "false", label: "false" },
                  ]}
                />
              ) : (
                <ListEditor label="Value" items={r.values} placeholder={placeholderFor(r.op)} empty="Add at least one value." onChange={(values) => setRow(i, { values })} />
              )}
              {readOnly ? null : (
                <div>
                  <Button variant="ghost" size="sm" icon={<Icon.Delete />} onClick={() => setRows(rows.filter((_, j) => j !== i))}>
                    Remove condition
                  </Button>
                </div>
              )}
            </div>
          ))}
          {readOnly ? null : (
            <div>
              <Button variant="secondary" size="sm" icon={<Icon.Add />} onClick={() => setRows([...rows, nextCondition(rows, catalogue)])}>
                Add condition
              </Button>
            </div>
          )}
        </div>
      </fieldset>
    </Card>
  );
}

const withCurrent = (names: string[], current: string) => (names.some((k) => same(k, current)) ? names : [current, ...names]).map((value) => ({ value }));

const placeholderFor = (op: string) =>
  op.includes("IpAddress") ? "10.0.0.0/8" : op.startsWith("Date") ? "2027-01-01T00:00:00Z" : op.startsWith("Numeric") ? "1000" : op.includes("Like") ? "${aws:username}/*" : "value";

/** A condition whose operator + key is not used yet (equal pairs would merge). */
function nextCondition(rows: Row[], c: PolicyCatalogue): Row {
  const free = (op: string, key: string) => !rows.some((r) => r.op === op && same(r.key, key));
  if (free("IpAddress", "aws:SourceIp")) return { op: "IpAddress", key: "aws:SourceIp", values: [] };
  const key = c.condition_keys.find((k) => free("StringEquals", k)) ?? c.condition_keys[0]!;
  return { op: "StringEquals", key, values: [] };
}

/** Checkboxes for the whole action catalogue, per service, with search. */
function ActionPicker({ catalogue, selected, onChange }: { catalogue: PolicyCatalogue; selected: string[]; onChange: (v: string[]) => void }) {
  const [q, setQ] = useState("");
  const needle = q.trim().toLowerCase();
  const has = (a: string) => selected.some((x) => same(x, a));
  const toggle = (a: string, on: boolean) => onChange(on ? [...selected, a] : selected.filter((x) => !same(x, a)));
  return (
    <Disclosure summary="Choose from the list of actions">
      <div className="stack">
        <SearchField value={q} onChange={setQ} placeholder="Search actions" />
        {catalogue.services.map((svc) => {
          const names = svc.actions.filter((a) => `${svc.name}:${a}`.toLowerCase().includes(needle));
          if (!names.length) return null;
          const all = `${svc.name}:*`;
          const everything = has(all) || has("*");
          return (
            <div key={svc.name} className="stack stack--sm">
              <Checkbox label={<strong>{all}</strong>} checked={everything} disabled={has("*")} onChange={(on) => toggle(all, on)} />
              <div className="check-grid">
                {names.map((a) => {
                  const full = `${svc.name}:${a}`;
                  return <Checkbox key={a} label={a} checked={everything || has(full)} disabled={everything} onChange={(on) => toggle(full, on)} />;
                })}
              </div>
            </div>
          );
        })}
      </div>
    </Disclosure>
  );
}
