import { useCallback, useEffect, useMemo, useState, type ReactNode } from "react";
import { api, ApiError, setUnauthenticatedHandler, type Session } from "./api";
import { canOf, CanProvider, type Can } from "./can";
import { Icon } from "./icons";
import { Login, MfaChallenge, MfaEnroll } from "./pages/Auth";
import { ClusterPage } from "./pages/Cluster";
import { Overview } from "./pages/Overview";
import { Simulator } from "./pages/Simulator";
import { Targets } from "./pages/Targets";
import { Account } from "./pages/Account";
import { BucketPage, Buckets } from "./pages/Buckets";
import { AllKeys, AllSessions, SecurityCenter } from "./pages/Security";
import { Users } from "./pages/iam/Users";
import { UserDetail } from "./pages/iam/UserDetail";
import { GroupDetailPage, Groups } from "./pages/iam/Groups";
import { PolicyEditor, Policies } from "./pages/iam/Policies";
import { ProviderEditor, Providers } from "./pages/iam/Providers";
import { MyKeys } from "./pages/iam/MyKeys";
import { match, navigate, usePath } from "./router";
import { Alert, Art, AuthLayout, Button, Logo, MenuItem, Spinner, ThemeToggle, UserMenu } from "./ui";

type State = { kind: "loading" } | { kind: "error"; message: string; art: "not-bootstrapped" | "connection-lost" } | { kind: "anon"; notice?: string } | { kind: "session"; session: Session };

export function App() {
  const [state, setState] = useState<State>({ kind: "loading" });

  const refresh = useCallback(async (notice?: string) => {
    try {
      setState({ kind: "session", session: await api.session() });
    } catch (e) {
      if (e instanceof ApiError && e.status === 401) setState({ kind: "anon", notice });
      else if (e instanceof ApiError && e.code === "NotBootstrapped")
        setState({ kind: "error", art: "not-bootstrapped", message: "This server has no users yet. Run `noglobe admin bootstrap` on the server, then reload this page." });
      else if (e instanceof ApiError && e.code === "TlsRequired")
        setState({ kind: "error", art: "connection-lost", message: "The console needs TLS when the server listens on a network address. Set tls_cert_file and tls_key_file in the [s3] section of the configuration." });
      else setState({ kind: "error", art: "connection-lost", message: e instanceof Error ? e.message : "Cannot reach the server." });
    }
  }, []);

  useEffect(() => {
    setUnauthenticatedHandler(() => setState({ kind: "anon", notice: "Your session has ended. Please sign in again." }));
    void refresh();
  }, [refresh]);

  // Permissions may have changed while the window was in the background.
  const signedIn = state.kind === "session" && state.session.status === "ok";
  useEffect(() => {
    if (!signedIn) return;
    const again = () => void api.session().then((session) => setState({ kind: "session", session }), () => undefined);
    window.addEventListener("focus", again);
    return () => window.removeEventListener("focus", again);
  }, [signedIn]);

  const signOut = useCallback(async () => {
    await api.logout().catch(() => undefined);
    navigate("/");
    setState({ kind: "anon", notice: "You have been signed out." });
  }, []);

  switch (state.kind) {
    case "loading":
      return (
        <div className="center-screen">
          <Spinner large />
        </div>
      );
    case "error":
      return (
        <AuthLayout title="Console unavailable">
          <Art name={state.art} />
          <Alert>{state.message}</Alert>
        </AuthLayout>
      );
    case "anon":
      return <Login notice={state.notice} onDone={() => void refresh()} />;
    case "session": {
      const s = state.session;
      if (s.status === "mfa_required") return <MfaChallenge user={s.user} onDone={() => void refresh()} onCancel={signOut} />;
      if (s.status === "mfa_enrollment_required") return <MfaEnroll user={s.user} onDone={() => void refresh()} onCancel={signOut} />;
      return <Shell session={s} onSignOut={signOut} onSessionChanged={() => void refresh()} />;
    }
  }
}

interface Page {
  path: string;
  label: string;
  subtitle: string;
  section: string;
  icon: ReactNode;
  /** The permission without which the page has nothing to show. */
  needs?: string;
}

const SSO = "/security/sso";

const PAGES: Page[] = [
  { path: "/", label: "Overview", subtitle: "Health of this deployment", section: "", needs: "admin:ServerInfo", icon: <Icon.Overview /> },
  { path: "/cluster", label: "Cluster", subtitle: "Nodes, disks and repairs", section: "", needs: "admin:ServerInfo", icon: <Icon.Cluster /> },
  { path: "/buckets", label: "Buckets", subtitle: "Store, browse and share objects", section: "Storage", icon: <Icon.Buckets /> },
  { path: "/access-keys", label: "My access keys", subtitle: "Your credentials for S3 clients", section: "Storage", icon: <Icon.AccessKeys /> },
  { path: "/targets", label: "Targets", subtitle: "Where buckets send notifications and copies", section: "Storage", needs: "admin:ManageConfig", icon: <Icon.Replication /> },
  { path: "/iam/users", label: "Users", subtitle: "People and applications that can sign in", section: "Identity", needs: "iam:ListUsers", icon: <Icon.Users /> },
  { path: "/iam/groups", label: "Groups", subtitle: "Grant policies to many users at once", section: "Identity", needs: "iam:ListGroups", icon: <Icon.Groups /> },
  { path: "/iam/policies", label: "Policies", subtitle: "What identities are allowed to do", section: "Identity", needs: "iam:ListPolicies", icon: <Icon.Policies /> },
  { path: "/simulator", label: "Policy simulator", subtitle: "Test what a user is allowed to do", section: "Identity", needs: "iam:SimulatePolicy", icon: <Icon.Simulator /> },
  { path: "/security", label: "Security center", subtitle: "What protects this deployment and what needs attention", section: "Security", needs: "iam:ListUsers", icon: <Icon.ShieldCheck /> },
  { path: SSO, label: "Single sign-on (OIDC)", subtitle: "Sign in with your organization's accounts", section: "Security", needs: "admin:ConfigureIdentity", icon: <Icon.IdentityProviders /> },
  { path: "/security/keys", label: "All access keys", subtitle: "S3 credentials of every user", section: "Security", needs: "iam:ListAccessKeys", icon: <Icon.MasterKey /> },
  { path: "/security/sessions", label: "Sessions", subtitle: "Who is signed in to the console", section: "Security", needs: "iam:ListUsers", icon: <Icon.Sessions /> },
  { path: "/account", label: "My account", subtitle: "Profile, password, two-factor and sessions", section: "Account", icon: <Icon.Account /> },
];

/** Resolve the current path to its nav entry and page body. */
function route(path: string, session: Session, can: Can, onSessionChanged: () => void): { page: Page; body: ReactNode } {
  // Without a view of the deployment, work begins at the buckets.
  if (path === "/" && !can("admin:ServerInfo")) path = "/buckets";
  const found = find(path, session, onSessionChanged);
  return found.page.needs && !can(found.page.needs) ? { page: found.page, body: <NoAccess /> } : found;
}

function find(path: string, session: Session, onSessionChanged: () => void): { page: Page; body: ReactNode } {
  const p = (to: string) => PAGES.find((x) => x.path === to)!;
  let m: Record<string, string> | null;
  if ((m = match("/iam/users/:name", path))) return { page: p("/iam/users"), body: <UserDetail key={m.name} name={m.name!} /> };
  if ((m = match("/iam/groups/:name", path))) return { page: p("/iam/groups"), body: <GroupDetailPage key={m.name} name={m.name!} /> };
  if (path === "/iam/new-policy") return { page: p("/iam/policies"), body: <PolicyEditor key="new" name={null} /> };
  if ((m = match("/iam/policies/:name", path))) return { page: p("/iam/policies"), body: <PolicyEditor key={m.name} name={m.name!} /> };
  if ((m = match("/buckets/:name", path))) return { page: p("/buckets"), body: <BucketPage key={m.name} name={m.name!} user={session.user} /> };
  if (path === "/security/new-sso") return { page: p(SSO), body: <ProviderEditor key="new" id={null} /> };
  if ((m = match("/security/sso/:id", path))) return { page: p(SSO), body: <ProviderEditor key={m.id} id={m.id!} /> };
  switch (path) {
    case "/cluster":
      return { page: p(path), body: <ClusterPage /> };
    case "/buckets":
      return { page: p(path), body: <Buckets /> };
    case "/targets":
      return { page: p(path), body: <Targets /> };
    case "/security":
      return { page: p(path), body: <SecurityCenter /> };
    case "/security/keys":
      return { page: p(path), body: <AllKeys /> };
    case "/security/sessions":
      return { page: p(path), body: <AllSessions /> };
    case SSO:
      return { page: p(path), body: <Providers /> };
    case "/iam/users":
      return { page: p(path), body: <Users /> };
    case "/iam/groups":
      return { page: p(path), body: <Groups /> };
    case "/iam/policies":
      return { page: p(path), body: <Policies /> };
    case "/simulator":
      return { page: p(path), body: <Simulator /> };
    case "/access-keys":
      return { page: p(path), body: <MyKeys session={session} /> };
    case "/account":
      return { page: p(path), body: <Account session={session} onChanged={onSessionChanged} /> };
    case "/":
      return { page: p("/"), body: <Overview user={session.user} /> };
    default:
      return { page: { ...p("/"), needs: undefined, label: "Not found", subtitle: "This page does not exist" }, body: <NotFound /> };
  }
}

function NotFound() {
  return (
    <div className="empty-art">
      <Art name="not-found" />
      <p className="muted">There is nothing at this address.</p>
      <Button variant="secondary" icon={<Icon.Overview />} onClick={() => navigate("/")}>
        Back to overview
      </Button>
    </div>
  );
}

function NoAccess() {
  return (
    <div className="empty-art">
      <Art name="not-found" />
      <h2 className="subhead">You have no access to this page</h2>
      <p className="muted">Your policies do not include it. Ask an administrator if you need it.</p>
      <Button variant="secondary" icon={<Icon.Buckets />} onClick={() => navigate("/buckets")}>
        Go to buckets
      </Button>
    </div>
  );
}

function Shell({ session, onSignOut, onSessionChanged }: { session: Session; onSignOut: () => void; onSessionChanged: () => void }) {
  const path = usePath();
  const can = useMemo(() => canOf(session), [session]);
  const { page, body } = route(path, session, can, onSessionChanged);
  const base = import.meta.env.BASE_URL.replace(/\/$/, "");
  const pages = PAGES.filter((p) => !p.needs || can(p.needs));
  const sections = [...new Set(pages.map((p) => p.section))];

  return (
    <div className="shell">
      <aside className="sidebar">
        <Logo />
        <nav className="nav" aria-label="Main">
          {sections.map((sec) => (
            <div key={sec} className="nav">
              {sec ? <span className="nav__section">{sec}</span> : null}
              {pages.filter((p) => p.section === sec).map((p) => (
                <a
                  key={p.path}
                  title={p.label}
                  href={base + p.path}
                  className={p.path === page.path ? "nav__item nav__item--active" : "nav__item"}
                  aria-current={p.path === page.path ? "page" : undefined}
                  onClick={(e) => {
                    e.preventDefault();
                    navigate(p.path);
                  }}
                >
                  {p.icon}
                  <span>{p.label}</span>
                </a>
              ))}
            </div>
          ))}
        </nav>
        <div className="sidebar__foot">
          <div className="node-pill">
            <span className="node-pill__dot" />
            Connected
          </div>
          <a className="sidebar__source" href="https://github.com/noglobeio/noglobe" target="_blank" rel="noreferrer">
            Open source, AGPL-3.0
          </a>
        </div>
      </aside>
      <div className="main">
        <header className="topbar">
          <div>
            <h1 className="topbar__title">{page.label}</h1>
            <p className="topbar__subtitle">{page.subtitle}</p>
          </div>
          <div className="topbar__user">
            <ThemeToggle />
            <UserMenu name={session.user} role={session.is_root ? "Root user" : session.permissions.length ? "Administrator" : "User"}>
              <MenuItem icon={<Icon.Account />} onClick={() => navigate("/account")}>
                My account
              </MenuItem>
              <MenuItem icon={<Icon.AccessKeys />} onClick={() => navigate("/access-keys")}>
                My access keys
              </MenuItem>
              <MenuItem icon={<Icon.SignOut />} onClick={onSignOut}>
                Sign out
              </MenuItem>
            </UserMenu>
          </div>
        </header>
        <main className="content">
          {session.trial ? <Alert tone="info">This server is only for trying noglobe. Everything in it is deleted when it stops.</Alert> : null}
          <CanProvider value={can}>{body}</CanProvider>
        </main>
      </div>
    </div>
  );
}
