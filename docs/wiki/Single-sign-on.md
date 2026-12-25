# Single sign-on

People can sign in to the console with an OpenID Connect provider such as
Keycloak, Microsoft Entra ID, Google Workspace, Okta or authentik. Root and an
administrator with `admin:ConfigureIdentity` set it up under **Security →
Single sign-on (OIDC)**. Root always keeps its local password, so a broken
provider cannot lock everybody out.

## Set it up

1. In the provider, create a **confidential web application** with the
   authorization code flow and this redirect address:
   `https://storage.example.com/_noglobe/v1/auth/sso/ID/callback`, where `ID` is the
   short name you choose in noglobe.
2. If noglobe is behind a proxy or reached by a name, set
   `public_url = "https://storage.example.com"` in `[auth]`.
3. In noglobe, add the provider: ID, display name, issuer, client ID and client
   secret. **Test connection** reads the provider's configuration.
4. Map the provider's groups to noglobe groups, for example `storage-admins` →
   `Admins`. Without a mapping new people can sign in at the provider but have
   no rights here, not even to open the console.

| Field | Meaning |
|---|---|
| Issuer | The provider's address, exactly as it appears in its tokens. HTTPS is required |
| Scopes | `openid` and what is needed for names and groups, e.g. `profile email groups` |
| Username claim | Claim that becomes the user name, e.g. `preferred_username` |
| Groups claim | Claim with the list of groups, e.g. `groups` |
| Group mapping | Provider group → noglobe groups. Updated at each sign-in |

## What happens at sign-in

- The first sign-in creates a user linked to the provider's permanent ID
  (issuer and subject), not to a name or address that could be reassigned. An
  existing local user is never taken over because the name matches.
- Groups from the mapping are added and removed to match the provider. Groups
  given by hand stay.
- Administrators also need noglobe's own second factor.
- A person removed at the provider cannot sign in again, but an open session
  lasts until it ends, and **access keys keep working**. Disable the user in
  noglobe to stop both at once.

noglobe uses PKCE, checks the token signature, issuer, audience, expiry and
nonce, and accepts only asymmetric signatures.
