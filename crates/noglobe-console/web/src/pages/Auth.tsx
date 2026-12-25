import { useCallback, useEffect, useState, type FormEvent } from "react";
import QRCode from "qrcode";
import { api, errorText, type EnrollStart, type Stage } from "../api";
import { useAction, useData } from "../hooks";
import { Icon } from "../icons";
import { Alert, AuthLayout, Button, Checkbox, CodeField, Disclosure, Field, Modal, Spinner, UsernameHint } from "../ui";

/** Texts for `?sso_error=` set by the sign-in callback. */
const SSO_ERRORS: Record<string, string> = {
  access_denied: "Sign-in was cancelled at the identity provider.",
  expired: "The sign-in took too long or was started in another browser. Try again.",
  provider_unavailable: "The identity provider did not answer. Try again later.",
  provider_error: "The identity provider reported an error. Contact your administrator.",
  invalid_response: "The answer of the identity provider could not be verified. Contact your administrator.",
  not_allowed: "Your account is not allowed to use this console. Ask your administrator for access.",
  name_taken: "Another user here already has your user name. Contact your administrator.",
  invalid_name: "The identity provider sent no usable user name. Contact your administrator.",
  try_later: "Too many failed attempts. Try again later.",
};

/** Read the callback's error once and remove it from the address. */
function takeSsoError(): string | null {
  const url = new URL(window.location.href);
  const code = url.searchParams.get("sso_error");
  if (code === null) return null;
  return SSO_ERRORS[code] ?? "Single sign-on failed. Try again.";
}

export function Login({ notice, onDone }: { notice?: string; onDone: (stage: Stage) => void }) {
  const [user, setUser] = useState("");
  const [password, setPassword] = useState("");
  const [error, setError] = useState<string | null>(takeSsoError);
  const [busy, setBusy] = useState(false);
  const [leaving, setLeaving] = useState<string | null>(null);
  // Without single sign-on (or if the list fails) the password form is enough.
  const providers = useData(() => api.providers(), []);

  useEffect(() => {
    if (window.location.search) window.history.replaceState(null, "", window.location.pathname);
  }, []);

  async function sso(id: string) {
    setLeaving(id);
    setError(null);
    try {
      window.location.assign((await api.ssoStart(id)).authorization_url);
    } catch (err) {
      setError(errorText(err));
      setLeaving(null);
    }
  }

  async function submit(e: FormEvent) {
    e.preventDefault();
    setBusy(true);
    setError(null);
    try {
      const r = await api.login(user.trim(), password);
      onDone(r.status);
    } catch (err) {
      setError(errorText(err));
    } finally {
      setPassword("");
      setBusy(false);
    }
  }

  return (
    <AuthLayout title="Welcome back" subtitle="Sign in to the noglobe console.">
      {notice ? <Alert tone="info">{notice}</Alert> : null}
      {error ? <Alert>{error}</Alert> : null}
      <form onSubmit={submit} className="stack">
        <Field label="User name" name="username" autoComplete="username" autoFocus required value={user} onChange={(e) => setUser(e.target.value)} />
        <Field label="Password" name="password" type="password" autoComplete="current-password" required value={password} onChange={(e) => setPassword(e.target.value)} />
        <Button type="submit" block busy={busy} icon={<Icon.ArrowRight />}>
          Sign in
        </Button>
      </form>
      {providers.data?.length ? (
        <div className="stack stack--md">
          <p className="divider">or</p>
          {providers.data.map((p) => (
            <Button key={p.id} variant="secondary" block busy={leaving === p.id} disabled={leaving !== null} icon={<Icon.IdentityProviders />} onClick={() => void sso(p.id)}>
              Continue with {p.name}
            </Button>
          ))}
        </div>
      ) : null}
    </AuthLayout>
  );
}

export function MfaChallenge({ user, onDone, onCancel }: { user: string; onDone: () => void; onCancel: () => void }) {
  const [recovery, setRecovery] = useState(false);
  const [code, setCode] = useState("");
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);

  async function submit(e: FormEvent) {
    e.preventDefault();
    setBusy(true);
    setError(null);
    try {
      await (recovery ? api.mfaRecovery(code) : api.mfa(code.replace(/\s/g, "")));
      onDone();
    } catch (err) {
      setError(errorText(err));
      setCode("");
    } finally {
      setBusy(false);
    }
  }

  return (
    <AuthLayout
      title="Two-factor authentication"
      subtitle={recovery ? "Enter one of your saved recovery codes. Each code works once." : <>Enter the 6-digit code from your authenticator app for <strong>{user}</strong>.</>}
    >
      {error ? <Alert>{error}</Alert> : null}
      <form onSubmit={submit} className="stack">
        {recovery ? (
          <Field label="Recovery code" name="recovery" autoComplete="off" autoFocus required placeholder="xxxxx-xxxxx" className="mono" value={code} onChange={(e) => setCode(e.target.value)} />
        ) : (
          <CodeField label="Authentication code" name="otp" autoFocus required value={code} onChange={(e) => setCode(e.target.value)} />
        )}
        <Button type="submit" block busy={busy} icon={<Icon.ShieldCheck />}>
          Verify
        </Button>
      </form>
      <div className="row row--between">
        <Button
          variant="ghost"
          size="sm"
          onClick={() => {
            setRecovery(!recovery);
            setCode("");
            setError(null);
          }}
        >
          {recovery ? "Use authenticator app" : "Use a recovery code"}
        </Button>
        <Button variant="ghost" size="sm" onClick={onCancel}>
          Sign in as someone else
        </Button>
      </div>
    </AuthLayout>
  );
}

/** Enrollment data and its QR code; `begin` requests them. */
function useEnrollment() {
  const [start, setStart] = useState<EnrollStart | null>(null);
  const [qr, setQr] = useState<string | null>(null);
  const begin = useCallback(async (password?: string) => {
    const s = await api.enrollStart(password);
    setQr(await QRCode.toDataURL(s.otpauth_uri, { margin: 0, width: 368, errorCorrectionLevel: "M" }));
    setStart(s);
  }, []);
  return { start, qr, begin };
}

function EnrollQr({ start, qr }: { start: EnrollStart | null; qr: string | null }) {
  return (
    <div className="stack">
      <div className="qr-frame">{qr ? <img src={qr} alt="QR code for the authenticator app" /> : <Spinner />}</div>
      {start ? (
        <Disclosure summary="Can't scan? Enter the key manually">
          <code className="secret">{start.secret.match(/.{1,4}/g)?.join(" ")}</code>
        </Disclosure>
      ) : null}
    </div>
  );
}

const cleanCode = (c: string) => c.replace(/\s/g, "");

/** Forced enrollment during sign-in. */
export function MfaEnroll({ user, onDone, onCancel }: { user: string; onDone: () => void; onCancel: () => void }) {
  const { start, qr, begin } = useEnrollment();
  const [code, setCode] = useState("");
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const [codes, setCodes] = useState<string[] | null>(null);

  useEffect(() => {
    let live = true;
    begin().catch((e) => live && setError(errorText(e)));
    return () => {
      live = false;
    };
  }, [begin]);

  async function submit(e: FormEvent) {
    e.preventDefault();
    if (!start) return;
    setBusy(true);
    setError(null);
    try {
      const r = await api.enrollFinish(start.enrollment_token, cleanCode(code));
      setCodes(r.recovery_codes);
    } catch (err) {
      setError(errorText(err));
      setCode("");
    } finally {
      setBusy(false);
    }
  }

  if (codes) return <RecoveryCodes user={user} codes={codes} onDone={onDone} />;

  return (
    <AuthLayout title="Secure your account" subtitle="Administrator accounts require an authenticator app such as 1Password, Bitwarden, Google or Microsoft Authenticator.">
      {error ? <Alert>{error}</Alert> : null}
      <ol className="steps">
        <li>
          <p className="steps__title">Scan the QR code</p>
          <EnrollQr start={start} qr={qr} />
        </li>
        <li>
          <p className="steps__title">Enter the 6-digit code</p>
          <form onSubmit={submit} className="stack">
            <CodeField label="Authentication code" name="otp" required value={code} onChange={(e) => setCode(e.target.value)} />
            <Button type="submit" block busy={busy} disabled={!start} icon={<Icon.ShieldCheck />}>
              Verify and enable
            </Button>
            <Button variant="secondary" block onClick={onCancel}>
              Cancel and sign out
            </Button>
          </form>
        </li>
      </ol>
    </AuthLayout>
  );
}

function RecoveryCodes({ user, codes, onDone }: { user: string; codes: string[]; onDone: () => void }) {
  const [saved, setSaved] = useState(false);
  return (
    <AuthLayout title="Save your recovery codes" subtitle="If you lose your authenticator, these codes are the only way back into your account.">
      <CodeList user={user} codes={codes} saved={saved} onSaved={setSaved} />
      <Button block disabled={!saved} onClick={onDone} icon={<Icon.ArrowRight />}>
        Continue to console
      </Button>
    </AuthLayout>
  );
}

function CodeList({ user, codes, saved, onSaved }: { user: string; codes: string[]; saved: boolean; onSaved: (v: boolean) => void }) {
  const [copied, setCopied] = useState(false);
  const text = `noglobe recovery codes for ${user}\nEach code can be used once.\n\n${codes.join("\n")}\n`;

  function download() {
    const url = URL.createObjectURL(new Blob([text], { type: "text/plain" }));
    const a = document.createElement("a");
    a.href = url;
    a.download = `noglobe-recovery-codes-${user}.txt`;
    a.click();
    URL.revokeObjectURL(url);
  }

  return (
    <div className="stack">
      <Alert tone="warning">They are shown only once. Store them in a password manager or another safe place.</Alert>
      <ul className="code-grid">
        {codes.map((c) => (
          <li key={c}>{c}</li>
        ))}
      </ul>
      <div className="row">
        <Button variant="secondary" size="sm" icon={copied ? <Icon.Copied /> : <Icon.Copy />} onClick={() => void navigator.clipboard?.writeText(text).then(() => setCopied(true))}>
          {copied ? "Copied" : "Copy"}
        </Button>
        <Button variant="secondary" size="sm" icon={<Icon.Download />} onClick={download}>
          Download
        </Button>
      </div>
      <Checkbox label="I have saved these codes" checked={saved} onChange={onSaved} />
    </div>
  );
}

/** Voluntary enrollment from My account: password, then QR + code, then recovery codes. */
export function MfaSetupModal({ user, hasPassword, open, onClose, onDone }: { user: string; hasPassword: boolean; open: boolean; onClose: () => void; onDone: () => void }) {
  return open ? <MfaSetup user={user} hasPassword={hasPassword} onClose={onClose} onDone={onDone} /> : null;
}

function MfaSetup({ user, hasPassword, onClose, onDone }: { user: string; hasPassword: boolean; onClose: () => void; onDone: () => void }) {
  const { start, qr, begin } = useEnrollment();
  const [password, setPassword] = useState("");
  const [code, setCode] = useState("");
  const [codes, setCodes] = useState<string[] | null>(null);
  const [saved, setSaved] = useState(false);
  const act = useAction();

  // Once enrolled, the dialog closes only after the codes are confirmed.
  const close = () => {
    if (!codes) onClose();
    else if (saved) onDone();
  };
  const submit = () => {
    if (codes) return close();
    if (!start) return void act.run(() => begin(hasPassword ? password : undefined)).then((ok) => ok && setPassword(""));
    void act.run(async () => setCodes((await api.enrollFinish(start.enrollment_token, cleanCode(code))).recovery_codes)).then((ok) => ok || setCode(""));
  };

  return (
    <Modal
      open
      title={codes ? "Save your recovery codes" : "Set up two-factor authentication"}
      onClose={close}
      onSubmit={submit}
      footer={
        <>
          {codes ? null : (
            <Button variant="secondary" onClick={onClose}>
              Cancel
            </Button>
          )}
          <Button type="submit" busy={act.busy} disabled={codes !== null && !saved}>
            {codes ? "Done" : start ? "Verify and enable" : "Continue"}
          </Button>
        </>
      }
    >
      <div className="stack">
        {act.error ? <Alert>{act.error}</Alert> : null}
        {codes ? (
          <CodeList user={user} codes={codes} saved={saved} onSaved={setSaved} />
        ) : start ? (
          <>
            <p className="muted small">Scan the code with an authenticator app, then enter the 6 digits it shows. Your other sessions will be signed out.</p>
            <EnrollQr start={start} qr={qr} />
            <CodeField label="Authentication code" name="otp" required autoFocus value={code} onChange={(e) => setCode(e.target.value)} />
          </>
        ) : !hasPassword ? (
          <p className="muted small">You will need an authenticator app on your phone. For your security this works only within 5 minutes after signing in.</p>
        ) : (
          <>
            <UsernameHint value={user} />
            <Field label="Current password" type="password" autoComplete="current-password" required autoFocus value={password} onChange={(e) => setPassword(e.target.value)} hint="Asked again to make sure it is you." />
          </>
        )}
      </div>
    </Modal>
  );
}
