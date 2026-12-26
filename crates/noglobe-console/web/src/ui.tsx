// The console's component library. This is the ONLY file allowed to render
// raw <button>/<input> elements or use control classes (btn, input, …);
// scripts/check-ui.mjs fails the build otherwise, so every button, field
// and badge in the console looks and behaves the same.

import { Fragment, useEffect, useId, useRef, useState, type ButtonHTMLAttributes, type FormEvent, type InputHTMLAttributes, type KeyboardEvent as KeyEvent, type ReactNode } from "react";
import { href, navigate } from "./router";
import { Icon, Illustration, LogoMark, LogoMarkSmall } from "./icons";
import { useTheme } from "./theme";

const cx = (...c: (string | false | null | undefined)[]) => c.filter(Boolean).join(" ");

export type Tone = "success" | "warning" | "danger" | "info" | "neutral";

// ---- Button ------------------------------------------------------------

export interface ButtonProps extends ButtonHTMLAttributes<HTMLButtonElement> {
  variant?: "primary" | "secondary" | "ghost" | "danger";
  size?: "sm" | "md";
  block?: boolean;
  busy?: boolean;
  icon?: ReactNode;
  /** Icon-only button; `label` becomes the accessible name. */
  iconOnly?: boolean;
  label?: string;
}

export function Button({ variant = "primary", size = "md", block, busy, icon, iconOnly, label, children, className, type = "button", disabled, ...rest }: ButtonProps) {
  return (
    <button
      type={type}
      className={cx("btn", `btn--${variant}`, size === "sm" && "btn--sm", block && "btn--block", iconOnly && "btn--icon", className)}
      disabled={busy || disabled}
      aria-label={iconOnly ? label : undefined}
      title={iconOnly ? label : undefined}
      aria-busy={busy || undefined}
      {...rest}
    >
      {busy ? <Spinner /> : icon}
      {iconOnly ? null : children}
    </button>
  );
}

export function CopyButton({ value, label = "Copy", text }: { value: string; label?: string; /** With a caption, as a full button. */ text?: string }) {
  const [done, setDone] = useState(false);
  return (
    <Button
      variant={text ? "secondary" : "ghost"}
      size={text ? "md" : "sm"}
      iconOnly={!text}
      label={done && !text ? "Copied" : label}
      icon={done ? <Icon.Copied /> : <Icon.Copy />}
      onClick={() => {
        void navigator.clipboard?.writeText(value).then(() => {
          setDone(true);
          setTimeout(() => setDone(false), 1500);
        });
      }}
    >
      {text ? (done ? "Copied" : text) : null}
    </Button>
  );
}

export function ThemeToggle() {
  const [theme, toggle] = useTheme();
  return (
    <Button
      variant="ghost"
      iconOnly
      label={theme === "dark" ? "Switch to light theme" : "Switch to dark theme"}
      icon={theme === "dark" ? <Icon.ThemeLight /> : <Icon.ThemeDark />}
      onClick={toggle}
    />
  );
}

export function Spinner({ large }: { large?: boolean }) {
  return <span className={cx("spinner", large && "spinner--lg")} aria-hidden="true" />;
}

// ---- Form controls ---------------------------------------------------------

export interface FieldProps extends InputHTMLAttributes<HTMLInputElement> {
  label: string;
  hint?: ReactNode;
  code?: boolean;
}

export function Field({ label, hint, code, className, ...rest }: FieldProps) {
  return (
    <label className="field">
      <span className="field__label">{label}</span>
      <input className={cx("input", code && "input--code", className)} {...rest} />
      {hint ? <span className="field__hint">{hint}</span> : null}
    </label>
  );
}

/** Six-digit authenticator code input. */
export function CodeField(props: Omit<FieldProps, "code">) {
  return <Field inputMode="numeric" autoComplete="one-time-code" pattern="[0-9 ]{6,7}" maxLength={7} code {...props} />;
}

export function Checkbox({ label, checked, disabled, hideLabel, onChange }: { label: ReactNode; checked: boolean; disabled?: boolean; hideLabel?: boolean; onChange: (v: boolean) => void }) {
  return (
    <label className="checkbox">
      <input type="checkbox" checked={checked} disabled={disabled} aria-label={hideLabel ? String(label) : undefined} onChange={(e) => onChange(e.target.checked)} />
      {hideLabel ? null : label}
    </label>
  );
}

/** Hidden user-name field so password managers attach the right account. */
export function UsernameHint({ value }: { value: string }) {
  return <input type="text" name="username" autoComplete="username" value={value} readOnly hidden />;
}

// ---- Display ---------------------------------------------------------------

const TONE_ICON: Record<Tone, (p: { className?: string }) => ReactNode> = {
  success: Icon.Success,
  warning: Icon.Warning,
  danger: Icon.Error,
  info: Icon.Info,
  neutral: Icon.Info,
};

export function Alert({ tone = "danger", children }: { tone?: Exclude<Tone, "neutral">; children: ReactNode }) {
  const I = TONE_ICON[tone];
  return (
    <div className={`alert alert--${tone}`} role={tone === "danger" ? "alert" : "status"}>
      <I />
      <div>{children}</div>
    </div>
  );
}

export function Badge({ tone, children }: { tone: Tone; children: ReactNode }) {
  return <span className={`badge badge--${tone}`}>{children}</span>;
}

export function Tag({ children }: { children: ReactNode }) {
  return <span className="tag">{children}</span>;
}

/** `flush` lets a table or list run edge to edge; its rows bring their own padding. */
export function Card({ title, icon, actions, flush, children }: { title?: string; icon?: ReactNode; actions?: ReactNode; flush?: boolean; children: ReactNode }) {
  return (
    <section className={cx("card", flush && "card--flush")}>
      {title || actions ? (
        <header className="card__head">
          <h2 className="card__title">
            {icon}
            {title}
          </h2>
          {actions}
        </header>
      ) : null}
      <div className="card__body">{children}</div>
    </section>
  );
}

/** One setting: what it is, how it is set, and the button to change it. */
export function SettingRow({ icon, title, state, hint, action }: { icon: ReactNode; title: string; state: ReactNode; hint: string; action?: ReactNode }) {
  return (
    <div className="setting">
      <div className="setting__icon">{icon}</div>
      <div className="setting__text">
        <div className="row">
          <h3 className="setting__title">{title}</h3>
          {state}
        </div>
        <p className="muted small">{hint}</p>
      </div>
      {action ? <div className="setting__action">{action}</div> : null}
    </div>
  );
}

export function Stat({ icon, label, value, tone }: { icon: ReactNode; label: string; value: ReactNode; tone?: "success" | "warning" }) {
  return (
    <div className={cx("stat", tone && `stat--${tone}`)}>
      <div className="stat__icon">{icon}</div>
      <div>
        <div className="stat__label">{label}</div>
        <div className="stat__value">{value}</div>
      </div>
    </div>
  );
}

export function Ring({ value, max, label }: { value: number; max: number; label: string }) {
  const r = 52;
  const c = 2 * Math.PI * r;
  const frac = max > 0 ? value / max : 0;
  return (
    <div className="ring" role="img" aria-label={`${value} of ${max} ${label}`}>
      <svg viewBox="0 0 120 120">
        <circle className="ring__track" cx="60" cy="60" r={r} fill="none" strokeWidth="10" />
        <circle className="ring__value" cx="60" cy="60" r={r} fill="none" strokeWidth="10" strokeDasharray={c} strokeDashoffset={c * (1 - frac)} />
      </svg>
      <div className="ring__label">
        <strong>
          {value}/{max}
        </strong>
        <span>{label}</span>
      </div>
    </div>
  );
}

export function KeyValue({ items }: { items: [string, ReactNode][] }) {
  return (
    <dl className="kv">
      {items.map(([k, v]) => (
        <Fragment key={k}>
          <dt>{k}</dt>
          <dd>{v}</dd>
        </Fragment>
      ))}
    </dl>
  );
}

export function Table({ head, rows }: { head: ReactNode[]; rows: { key: string; cells: ReactNode[] }[] }) {
  return (
    <div className="table-wrap">
      <table className="table">
        <thead>
          <tr>
            {head.map((h, i) => (
              <th key={i}>{h}</th>
            ))}
          </tr>
        </thead>
        <tbody>
          {rows.map((r) => (
            <tr key={r.key}>
              {r.cells.map((c, i) => (
                <td key={i}>{c}</td>
              ))}
            </tr>
          ))}
        </tbody>
      </table>
    </div>
  );
}

export function Result({ tone, title, children }: { tone: "success" | "danger"; title: string; children: ReactNode }) {
  return (
    <div className={`result result--${tone}`} role="status">
      {tone === "success" ? <Icon.Success /> : <Icon.Error />}
      <div>
        <div className="result__title">{title}</div>
        <div className="result__text">{children}</div>
      </div>
    </div>
  );
}

export function Empty({ icon, children }: { icon: ReactNode; children: ReactNode }) {
  return (
    <div className="empty">
      {icon}
      <p>{children}</p>
    </div>
  );
}

export function Logo({ large }: { large?: boolean }) {
  return (
    <span className={cx("logo", large && "logo--lg")}>
      {large ? <LogoMark className="logo__mark" /> : <LogoMarkSmall className="logo__mark" />}
      noglobe
    </span>
  );
}

export function Avatar({ name }: { name: string }) {
  return (
    <span className="avatar" aria-hidden="true">
      {name.charAt(0).toUpperCase()}
    </span>
  );
}

// ---- Auth layout -------------------------------------------------------------

export function AuthLayout({ title, subtitle, children }: { title: string; subtitle?: ReactNode; children: ReactNode }) {
  return (
    <main className="auth">
      <aside className="auth__brand">
        <svg className="auth__horizon" viewBox="0 0 700 400" preserveAspectRatio="xMidYMax slice" fill="none" stroke="currentColor" strokeWidth="1.25" aria-hidden="true">
          <path className="ng-accent" d="M448 258a68 68 0 0 1 136 0" />
          <path d="M0 258H700" />
          <path d="M0 312L260 278L470 306L700 284" />
        </svg>
        <Logo large />
        <div className="auth__pitch">
          <h2 className="auth__headline">
            Object storage
            <br />
            <em>you fully own.</em>
          </h2>
          <ul className="auth__features">
            <li>
              <Icon.Mfa /> Argon2id passwords and mandatory MFA for administrators
            </li>
            <li>
              <Icon.Replication /> Raft-replicated metadata, crash-safe storage engine
            </li>
            <li>
              <Icon.Encryption /> Secrets sealed with AES-256-GCM under your master key
            </li>
          </ul>
        </div>
        <p className="auth__legal">Self-hosted · runs entirely on your infrastructure</p>
      </aside>
      <div className="auth__main">
        <div className="auth__corner">
          <ThemeToggle />
        </div>
        <div className="auth__panel">
          <span className="auth__mobile-logo">
            <Logo />
          </span>
          <div className="stack stack--sm">
            <h1 className="auth__title">{title}</h1>
            {subtitle ? <p className="muted">{subtitle}</p> : null}
          </div>
          {children}
        </div>
      </div>
    </main>
  );
}

const ART = {
  "empty-buckets": Illustration.EmptyBuckets,
  "empty-users": Illustration.EmptyUsers,
  "no-results": Illustration.NoResults,
  "not-bootstrapped": Illustration.NotBootstrapped,
  "connection-lost": Illustration.ConnectionLost,
  "not-found": Illustration.NotFound,
} as const;

/** Empty-state / error illustration. */
export function Art({ name }: { name: keyof typeof ART }) {
  const A = ART[name];
  return <A className="art" />;
}

// ---- More form controls --------------------------------------------------------

export function Select({ label, value, onChange, options, hint, placeholder }: { label: string; value: string; onChange: (v: string) => void; options: { value: string; label?: string }[]; hint?: ReactNode; placeholder?: string }) {
  return (
    <label className="field">
      <span className="field__label">{label}</span>
      <span className="select">
        <select className="input select__control" value={value} onChange={(e) => onChange(e.target.value)}>
          {placeholder !== undefined ? (
            <option value="" disabled>
              {placeholder}
            </option>
          ) : null}
          {options.map((o) => (
            <option key={o.value} value={o.value}>
              {o.label ?? o.value}
            </option>
          ))}
        </select>
        <Icon.ChevronDown className="select__chevron" />
      </span>
      {hint ? <span className="field__hint">{hint}</span> : null}
    </label>
  );
}

const DAY = 86_400;
const LIFETIMES: [number, string][] = [
  [DAY / 24, "1 hour"],
  [DAY, "1 day"],
  [7 * DAY, "7 days"],
  [30 * DAY, "30 days"],
  [90 * DAY, "90 days"],
  [365 * DAY, "1 year"],
];

/** How long something lasts, in seconds; null: for ever (only with `forever`), NaN: not valid. */
export function LifetimeSelect({ label, initial, onChange, maxDays, forever, hint }: { label: string; initial: number | null; onChange: (seconds: number | null) => void; maxDays: number; forever?: string; hint?: ReactNode }) {
  const [choice, setChoice] = useState(initial === null ? "" : String(initial));
  const [days, setDays] = useState("60");
  const custom = (v: string) => {
    const n = Number(v);
    return v.trim() && Number.isInteger(n) && n >= 1 && n <= maxDays ? n * DAY : NaN;
  };
  return (
    <>
      <Select
        label={label}
        value={choice}
        onChange={(v) => {
          setChoice(v);
          onChange(v === "" ? null : v === "days" ? custom(days) : Number(v));
        }}
        options={[...(forever ? [{ value: "", label: forever }] : []), ...LIFETIMES.map(([s, l]) => ({ value: String(s), label: l })), { value: "days", label: "Another number of days" }]}
        hint={hint}
      />
      {choice === "days" ? (
        <Field
          label="Days"
          type="number"
          min={1}
          max={maxDays}
          value={days}
          onChange={(e) => {
            setDays(e.target.value);
            onChange(custom(e.target.value));
          }}
        />
      ) : null}
    </>
  );
}

/** A text field with suggestions: any text is possible, the list helps to find it. */
export function Combobox({ label, value, onChange, options, hint, placeholder, required, className }: { label: string; value: string; onChange: (v: string) => void; options: string[]; hint?: ReactNode; placeholder?: string; required?: boolean; className?: string }) {
  const id = useId();
  const [open, setOpen] = useState(false);
  const [typed, setTyped] = useState(false);
  const [active, setActive] = useState(-1);
  const list = useRef<HTMLUListElement>(null);
  // Everything until something is typed, so that another choice is one click away.
  const words = typed ? value.toLowerCase().split(/\s+/).filter(Boolean) : [];
  const shown = options.filter((o) => words.every((w) => o.toLowerCase().includes(w)));
  const visible = open && shown.length > 0;

  useEffect(() => {
    if (visible) list.current?.children[active]?.scrollIntoView({ block: "nearest" });
  }, [visible, active]);

  function show() {
    if (open) return;
    setOpen(true);
    setTyped(false);
    setActive(options.indexOf(value));
  }
  function choose(o: string) {
    onChange(o);
    setOpen(false);
  }
  function onKeyDown(e: KeyEvent<HTMLInputElement>) {
    if (e.key === "ArrowDown" || e.key === "ArrowUp") {
      e.preventDefault();
      if (!open) return show();
      const step = e.key === "ArrowDown" ? 1 : -1;
      setActive((a) => (shown.length ? (a < 0 && step < 0 ? shown.length - 1 : (a + step + shown.length) % shown.length) : -1));
    } else if (e.key === "Enter" && visible && shown[active] !== undefined) {
      e.preventDefault();
      choose(shown[active]);
    } else if (e.key === "Escape" && visible) {
      e.preventDefault();
      e.stopPropagation();
      setOpen(false);
    }
  }
  return (
    <div className="field">
      <label className="field__label" htmlFor={id}>
        {label}
      </label>
      <div className="select">
        <input
          id={id}
          className={cx("input select__control select__control--text", className)}
          role="combobox"
          aria-expanded={visible}
          aria-controls={`${id}-list`}
          aria-autocomplete="list"
          aria-activedescendant={visible && active >= 0 ? `${id}-${active}` : undefined}
          autoComplete="off"
          spellCheck={false}
          required={required}
          placeholder={placeholder}
          value={value}
          onChange={(e) => {
            onChange(e.target.value);
            setOpen(true);
            setTyped(true);
            setActive(e.target.value ? 0 : -1);
          }}
          onClick={show}
          onKeyDown={onKeyDown}
          onBlur={() => setOpen(false)}
        />
        <Icon.ChevronDown className="select__chevron" />
        {visible ? (
          // Pressing the mouse here must not take the focus from the field.
          <ul ref={list} id={`${id}-list`} role="listbox" aria-label={label} className="options" onMouseDown={(e) => e.preventDefault()}>
            {shown.map((o, i) => (
              <li key={o} id={`${id}-${i}`} role="option" aria-selected={o === value} className={cx("options__item", i === active && "options__item--active", className)} onClick={() => choose(o)}>
                <span className="wrap">{o}</span>
                {o === value ? <Icon.Success className="options__check" /> : null}
              </li>
            ))}
          </ul>
        ) : null}
      </div>
      {hint ? <span className="field__hint">{hint}</span> : null}
    </div>
  );
}

export function TextArea({ label, value, onChange, rows = 8, code, invalid, hint, readOnly }: { label: string; value: string; onChange?: (v: string) => void; rows?: number; code?: boolean; invalid?: boolean; hint?: ReactNode; readOnly?: boolean }) {
  return (
    <label className="field">
      <span className="field__label">{label}</span>
      <textarea
        className={cx("input", "textarea", code && "textarea--code", invalid && "input--invalid")}
        value={value}
        rows={rows}
        readOnly={readOnly}
        spellCheck={false}
        aria-invalid={invalid || undefined}
        onChange={(e) => onChange?.(e.target.value)}
        onKeyDown={(e) => {
          // Tab inserts two spaces in code editors instead of leaving the field.
          if (code && !readOnly && e.key === "Tab" && !e.shiftKey) {
            e.preventDefault();
            const t = e.currentTarget;
            const { selectionStart: a, selectionEnd: b } = t;
            const next = t.value.slice(0, a) + "  " + t.value.slice(b);
            onChange?.(next);
            requestAnimationFrame(() => t.setSelectionRange(a + 2, a + 2));
          }
        }}
      />
      {hint ? <span className="field__hint">{hint}</span> : null}
    </label>
  );
}

export function SearchField({ value, onChange, placeholder = "Search" }: { value: string; onChange: (v: string) => void; placeholder?: string }) {
  return (
    <label className="search">
      <Icon.Search />
      <input className="input search__input" type="search" value={value} placeholder={placeholder} aria-label={placeholder} onChange={(e) => onChange(e.target.value)} />
    </label>
  );
}

/** Two or three exclusive choices shown side by side. */
export function Segmented({ label, value, onChange, options, hideLabel }: { label: string; value: string; onChange: (v: string) => void; options: { value: string; label: string; icon?: ReactNode }[]; hideLabel?: boolean }) {
  return (
    <div className="field" role="group" aria-label={label}>
      {hideLabel ? null : <span className="field__label">{label}</span>}
      <div className="segmented">
        {options.map((o) => (
          <button key={o.value} type="button" className="segmented__item" aria-pressed={o.value === value} aria-label={o.label} title={o.icon ? o.label : undefined} onClick={() => o.value !== value && onChange(o.value)}>
            {o.icon ?? o.label}
          </button>
        ))}
      </div>
    </div>
  );
}

/** Tags as chips: `key=value`. A second value for a key replaces the first. */
export function TagEditor({ label, tags, onChange }: { label: string; tags: Record<string, string>; onChange: (t: Record<string, string>) => void }) {
  const items = Object.entries(tags).map(([k, v]) => `${k}=${v}`);
  const parse = (all: string[]) =>
    Object.fromEntries(
      all.map((x) => {
        const i = x.indexOf("=");
        return i < 0 ? [x, ""] : [x.slice(0, i).trim(), x.slice(i + 1).trim()];
      }),
    );
  return <ListEditor label={label} items={items} onChange={(v) => onChange(parse(v))} placeholder="project=apollo" empty="No tags" spaces />;
}

/** Editable list of strings: chips plus a field. Enter or a paste of several lines adds. */
export function ListEditor({ label, items, onChange, placeholder, empty, spaces }: { label: string; items: string[]; onChange: (v: string[]) => void; placeholder?: string; empty: string; /** Items may contain spaces. */ spaces?: boolean }) {
  const [text, setText] = useState("");
  function add() {
    const fresh = text
      .split(spaces ? /[\r\n]+/ : /\s+/)
      .map((x) => x.trim())
      .filter((x) => x && !items.includes(x));
    if (fresh.length) onChange([...items, ...new Set(fresh)]);
    setText("");
  }
  return (
    <div className="stack stack--md">
      <ChipList empty={empty}>
        {items.map((v) => (
          <Chip key={v} removeLabel={`Remove ${v}`} onRemove={() => onChange(items.filter((x) => x !== v))}>
            <code>{v}</code>
          </Chip>
        ))}
      </ChipList>
      <div className="picker">
        <Field
          label={label}
          value={text}
          placeholder={placeholder}
          className="mono"
          autoComplete="off"
          spellCheck={false}
          onChange={(e) => setText(e.target.value)}
          onKeyDown={(e) => {
            if (e.key === "Enter") {
              e.preventDefault();
              add();
            }
          }}
        />
        <Button variant="secondary" icon={<Icon.Add />} disabled={!text.trim()} onClick={add}>
          Add
        </Button>
      </div>
    </div>
  );
}

export function Disclosure({ summary, children }: { summary: string; children: ReactNode }) {
  return (
    <details className="disclosure">
      <summary>{summary}</summary>
      {children}
    </details>
  );
}

// ---- Files -----------------------------------------------------------------------

/** Button that opens the file picker. */
export function FileButton({ icon, children, onFiles }: { icon?: ReactNode; children: ReactNode; onFiles: (f: File[]) => void }) {
  const ref = useRef<HTMLInputElement>(null);
  return (
    <>
      <Button icon={icon} onClick={() => ref.current?.click()}>
        {children}
      </Button>
      <input
        ref={ref}
        type="file"
        multiple
        hidden
        aria-label="Files to upload"
        onChange={(e) => {
          onFiles([...(e.target.files ?? [])]);
          e.target.value = "";
        }}
      />
    </>
  );
}

/** Area that accepts dropped files. */
export function DropZone({ disabled, hint, onFiles, children }: { disabled?: boolean; hint: string; onFiles: (f: File[]) => void; children: ReactNode }) {
  const [over, setOver] = useState(false);
  if (disabled) return <>{children}</>;
  return (
    <div
      className="drop"
      onDragOver={(e) => {
        if (!e.dataTransfer.types.includes("Files")) return;
        e.preventDefault();
        setOver(true);
      }}
      onDragLeave={(e) => {
        if (!e.currentTarget.contains(e.relatedTarget as Node | null)) setOver(false);
      }}
      onDrop={(e) => {
        e.preventDefault();
        setOver(false);
        // Folders arrive as entries without content; only files can be sent.
        const files = [...e.dataTransfer.items].filter((i) => i.webkitGetAsEntry()?.isFile !== false).map((i) => i.getAsFile());
        const real = files.filter((f): f is File => f !== null);
        if (real.length) onFiles(real);
      }}
    >
      {children}
      {over ? (
        <div className="drop__over">
          <Icon.Upload />
          {hint}
        </div>
      ) : null}
    </div>
  );
}

/** Download through the browser, so large files never pass through page memory. */
export function DownloadLink({ url, label, primary }: { url: string; label: string; primary?: boolean }) {
  return (
    <a className={cx("btn", primary ? "btn--primary" : "btn--ghost btn--sm btn--icon")} href={url} download aria-label={label} title={label}>
      <Icon.Download />
      {primary ? label : null}
    </a>
  );
}

export function Progress({ value, label }: { value: number; label: string }) {
  const now = Math.round(Math.min(1, Math.max(0, value)) * 100);
  return <progress className="progress" max={100} value={now} aria-label={label} />;
}

/** Grid of files and folders. */
export function Tiles({ children }: { children: ReactNode }) {
  return <div className="tiles">{children}</div>;
}

export function Tile({ label, meta, icon, image, selected, onSelect, onOpen }: { label: string; meta: string; icon: ReactNode; image?: string; selected?: boolean; onSelect: (on: boolean) => void; onOpen: () => void }) {
  const [broken, setBroken] = useState(false);
  return (
    <div className={cx("tile", selected && "tile--selected")}>
      <button type="button" className="tile__open" onClick={onOpen} title={label}>
        <span className="tile__thumb">{image && !broken ? <img src={image} alt="" loading="lazy" decoding="async" onError={() => setBroken(true)} /> : icon}</span>
        <span className="tile__name">{label}</span>
        <span className="tile__meta">{meta}</span>
      </button>
      {selected === undefined ? null : (
        <span className="tile__check">
          <Checkbox hideLabel label={`Select ${label}`} checked={selected} onChange={onSelect} />
        </span>
      )}
    </div>
  );
}

// ---- Navigation ------------------------------------------------------------------

/** In-app link (history navigation, real href for open-in-new-tab). */
export function Link({ to, children, strong }: { to: string; children: ReactNode; strong?: boolean }) {
  return (
    <a
      className={cx("link", strong && "link--strong")}
      href={href(to)}
      onClick={(e) => {
        if (e.metaKey || e.ctrlKey || e.shiftKey || e.button !== 0) return;
        e.preventDefault();
        navigate(to);
      }}
    >
      {children}
    </a>
  );
}

/** Text that acts, e.g. a folder in a table. */
export function TextButton({ icon, children, onClick }: { icon?: ReactNode; children: ReactNode; onClick: () => void }) {
  return (
    <button type="button" className="text-btn" onClick={onClick}>
      {icon}
      <span>{children}</span>
    </button>
  );
}

/** Clickable folder path inside a bucket. */
export function PathBar({ root, path, onOpen }: { root: string; path: string; onOpen: (prefix: string) => void }) {
  const parts = path.split("/").slice(0, -1);
  return (
    <nav className="crumbs" aria-label="Folder">
      <TextButton icon={<Icon.Buckets />} onClick={() => onOpen("")}>
        {root}
      </TextButton>
      {parts.map((p, i) => (
        <Fragment key={i}>
          <Icon.ChevronRight className="crumbs__sep" />
          <TextButton onClick={() => onOpen(parts.slice(0, i + 1).join("/") + "/")}>{p || "/"}</TextButton>
        </Fragment>
      ))}
    </nav>
  );
}

/** Sections of one page. */
export function Tabs({ label, value, onChange, options }: { label: string; value: string; onChange: (v: string) => void; options: { value: string; label: string }[] }) {
  return (
    <div className="tabs" role="group" aria-label={label}>
      {options.map((o) => (
        <button key={o.value} type="button" className="tabs__item" aria-pressed={o.value === value} onClick={() => onChange(o.value)}>
          {o.label}
        </button>
      ))}
    </div>
  );
}

/** Account menu of the top bar. Native <details>; closes on Esc and outside clicks. */
export function UserMenu({ name, role, children }: { name: string; role: string; children: ReactNode }) {
  const ref = useRef<HTMLDetailsElement>(null);
  useEffect(() => {
    const close = (e: Event) => {
      const d = ref.current;
      if (!d?.open) return;
      if (e instanceof KeyboardEvent ? e.key === "Escape" : !d.contains(e.target as Node)) d.open = false;
    };
    document.addEventListener("pointerdown", close);
    document.addEventListener("keydown", close);
    return () => {
      document.removeEventListener("pointerdown", close);
      document.removeEventListener("keydown", close);
    };
  }, []);
  return (
    <details ref={ref} className="menu">
      <summary className="menu__trigger" aria-label={`Account menu for ${name}`}>
        <Avatar name={name} />
        <span className="menu__who">
          <strong>{name}</strong>
          <span>{role}</span>
        </span>
        <Icon.ChevronDown className="menu__chevron" />
      </summary>
      <div className="menu__list" onClick={() => ref.current && (ref.current.open = false)}>
        {children}
      </div>
    </details>
  );
}

export function MenuItem({ icon, children, onClick }: { icon: ReactNode; children: ReactNode; onClick: () => void }) {
  return (
    <button type="button" className="menu__item" onClick={onClick}>
      {icon}
      {children}
    </button>
  );
}

export function Breadcrumbs({ items }: { items: { label: string; to?: string }[] }) {
  return (
    <nav className="crumbs" aria-label="Breadcrumb">
      {items.map((it, i) => (
        <Fragment key={i}>
          {i > 0 ? <Icon.ChevronRight className="crumbs__sep" /> : null}
          {it.to ? <Link to={it.to}>{it.label}</Link> : <span aria-current="page">{it.label}</span>}
        </Fragment>
      ))}
    </nav>
  );
}

/** Title row of a detail page: icon tile, name, badges and actions. */
export function EntityHeader({ icon, title, badges, actions, meta }: { icon: ReactNode; title: string; badges?: ReactNode; actions?: ReactNode; meta?: ReactNode }) {
  return (
    <header className="entity">
      <div className="entity__icon">{icon}</div>
      <div className="entity__text">
        <div className="row">
          <h2 className="entity__title">{title}</h2>
          {badges}
        </div>
        {meta ? <p className="muted small">{meta}</p> : null}
      </div>
      {actions ? <div className="entity__actions">{actions}</div> : null}
    </header>
  );
}

/** Toolbar above a list: search on the left, actions on the right. */
export function Toolbar({ children }: { children: ReactNode }) {
  return <div className="toolbar">{children}</div>;
}

/** Removable chip (attached policy, group membership…). */
export function Chip({ children, onRemove, removeLabel, icon, to }: { children: ReactNode; onRemove?: () => void; removeLabel?: string; icon?: ReactNode; to?: string }) {
  return (
    <span className="chip">
      {icon}
      {to ? <Link to={to}>{children}</Link> : <span>{children}</span>}
      {onRemove ? (
        <button type="button" className="chip__remove" aria-label={removeLabel} title={removeLabel} onClick={onRemove}>
          <Icon.Close />
        </button>
      ) : null}
    </span>
  );
}

export function ChipList({ children, empty }: { children: ReactNode[]; empty: string }) {
  return children.length ? <div className="chips">{children}</div> : <p className="muted small">{empty}</p>;
}

// ---- Dialogs ---------------------------------------------------------------------

/**
 * Modal dialog on the native <dialog> element (focus trap, Esc, inert
 * background for free). Content is a form so Enter submits.
 */
export function Modal({ open, title, onClose, onSubmit, children, footer, wide }: { open: boolean; title: string; onClose: () => void; onSubmit?: () => void; children: ReactNode; footer: ReactNode; wide?: boolean }) {
  const ref = useRef<HTMLDialogElement>(null);
  useEffect(() => {
    const d = ref.current;
    if (!d) return;
    if (open && !d.open) d.showModal();
    if (!open && d.open) d.close();
  }, [open]);
  return (
    <dialog
      ref={ref}
      className={cx("modal", wide && "modal--wide")}
      // The event comes late: the dialog may have been opened again since.
      onClose={() => !ref.current?.open && onClose()}
      onCancel={(e) => { e.preventDefault(); onClose(); }} aria-labelledby="modal-title">
      {open ? (
        <form
          method="dialog"
          className="modal__form"
          onSubmit={(e: FormEvent) => {
            e.preventDefault();
            onSubmit?.();
          }}
        >
          <header className="modal__head">
            <h2 id="modal-title" className="modal__title">
              {title}
            </h2>
            <Button variant="ghost" size="sm" iconOnly label="Close" icon={<Icon.Close />} onClick={onClose} />
          </header>
          <div className="modal__body">{children}</div>
          <footer className="modal__foot">{footer}</footer>
        </form>
      ) : null}
    </dialog>
  );
}

/** Panel sliding in from the right, for looking at one item of a list. */
export function Drawer({ icon, title, meta, actions, onClose, children }: { icon: ReactNode; title: string; meta: string; actions: ReactNode; onClose: () => void; children: ReactNode }) {
  const ref = useRef<HTMLDialogElement>(null);
  useEffect(() => {
    if (ref.current && !ref.current.open) ref.current.showModal();
  }, []);
  return (
    <dialog
      ref={ref}
      className="drawer"
      aria-label={title}
      onCancel={(e) => {
        e.preventDefault();
        onClose();
      }}
      onClick={(e) => {
        // The backdrop belongs to the dialog element itself.
        if (e.target === e.currentTarget) onClose();
      }}
    >
      <div className="drawer__panel">
        <header className="drawer__head">
          <span className="drawer__icon">{icon}</span>
          <div className="drawer__text">
            <h2 className="drawer__title">{title}</h2>
            <p className="muted small">{meta}</p>
          </div>
          <div className="row">
            {actions}
            <Button variant="ghost" size="sm" iconOnly label="Close" icon={<Icon.Close />} onClick={onClose} />
          </div>
        </header>
        <div className="drawer__body">{children}</div>
      </div>
    </dialog>
  );
}

/**
 * Confirmation for destructive actions. With `typeToConfirm`, the action
 * stays disabled until the exact name is typed.
 */
export function ConfirmDialog({ open, title, children, actionLabel, typeToConfirm, busy, error, onConfirm, onClose }: { open: boolean; title: string; children: ReactNode; actionLabel: string; typeToConfirm?: string; busy?: boolean; error?: string | null; onConfirm: () => void; onClose: () => void }) {
  const [typed, setTyped] = useState("");
  useEffect(() => {
    if (open) setTyped("");
  }, [open]);
  const ready = !typeToConfirm || typed === typeToConfirm;
  return (
    <Modal
      open={open}
      title={title}
      onClose={onClose}
      onSubmit={() => ready && onConfirm()}
      footer={
        <>
          <Button variant="secondary" onClick={onClose}>
            Cancel
          </Button>
          <Button variant="danger" type="submit" busy={busy} disabled={!ready}>
            {actionLabel}
          </Button>
        </>
      }
    >
      <div className="stack">
        {error ? <Alert>{error}</Alert> : null}
        <div className="muted">{children}</div>
        {typeToConfirm ? (
          <Field label={`Type ${typeToConfirm} to confirm`} value={typed} autoComplete="off" spellCheck={false} onChange={(e) => setTyped(e.target.value)} className="mono" />
        ) : null}
      </div>
    </Modal>
  );
}

/** A secret shown exactly once, with copy and download. */
export function SecretReveal({ items, filename }: { items: [string, string][]; filename: string }) {
  return (
    <div className="stack">
      <Alert tone="warning">This is the only time the secret is shown. Store it in a password manager or secret store now.</Alert>
      <div className="secret">
        {items.map(([k, v]) => (
          <div key={k} className="secret__row">
            <span className="secret__label">{k}</span>
            <code className="secret__value">{v}</code>
            <CopyButton value={v} label={`Copy ${k.toLowerCase()}`} />
          </div>
        ))}
      </div>
      <div>
        <Button
          variant="secondary"
          size="sm"
          icon={<Icon.Download />}
          onClick={() => {
            const blob = new Blob([JSON.stringify(Object.fromEntries(items.map(([k, v]) => [k.toLowerCase().replace(/ /g, "_"), v])), null, 2)], { type: "application/json" });
            const a = document.createElement("a");
            a.href = URL.createObjectURL(blob);
            a.download = filename;
            a.click();
            setTimeout(() => URL.revokeObjectURL(a.href), 1000);
          }}
        >
          Download JSON
        </Button>
      </div>
    </div>
  );
}

/** Loading / error wrapper for a page's data. */
export function Loader<T>({ data, error, children }: { data: T | null; error: string | null; children: (d: T) => ReactNode }) {
  if (error) return <Alert>{error}</Alert>;
  if (data === null)
    return (
      <div className="loading">
        <Spinner large />
      </div>
    );
  return <>{children(data)}</>;
}
