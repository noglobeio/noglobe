# Users and policies

## Users

- **root** is created by `noglobe setup`, or in a cluster by `noglobe admin bootstrap`. It may do everything and
  cannot be limited by policies. Use it to set things up, then work with normal
  users.
- **Users** sign in to the console and own access keys. A user without a
  password can only use access keys, which suits applications.
- **Groups** give the same policies to many users.
- **Service accounts** are access keys with a policy of their own. They may do
  what the owner may do **and** the key's policy allows. Give each application
  its own: **Connect an application** on the page of a bucket makes one for this bucket only.

Two-factor authentication (TOTP, as in common authenticator apps) is required
for root and for everyone with administrative rights, and optional for others.
Each enrollment gives ten recovery codes that work once each.

## Keys for administration

Programs can manage users, keys, policies and the cluster too, with the
[libraries](Clients.md#administration) or the [management API](Console-API.md). A key can do this
only if it is a service account whose policy names the actions, for example:

```json
{ "Version": "2012-10-17",
  "Statement": [{ "Effect": "Allow", "Action": ["iam:CreateUser", "iam:CreateServiceAccount"], "Resource": "*" }] }
```

- Personal keys, and keys whose policy has only `s3:` actions, never get these rights, also
  not those of root.
- Only somebody who has the rights themselves can put them into a key, signed in with a second
  factor.
- Such a key cannot change the user it belongs to, and cannot give others more than it may do.
- It works without a second factor, so store it like a password of an administrator, and let it
  expire.

## Built-in policies

| Policy | Allows |
|---|---|
| `ReadOnly` | List buckets, list and read objects |
| `ReadWrite` | All S3 operations |
| `WriteOnly` | Upload only |
| `StorageAdmin` | All S3 operations, targets, disks, server information. No users, no single sign-on |
| `IamAdmin` | Manage users, groups, policies and keys. No objects, no single sign-on |
| `SecurityAudit` | Read users, policies, keys, sessions and server information; change nothing |
| `Diagnostics` | See server information and metrics |
| `ConsoleAdmin` | Everything |

Each of them that is meant for people includes `console:Login`. Without that
permission a user cannot open the console.

`StorageAdmin` and `SecurityAudit` are new in 0.4. An installation that was set
up with an older version does not have them; create policies with the same
content if you need them.

## Who may do what in the console

A new user may do nothing. What the policies allow decides which pages and
buttons the console shows, and the server checks every request again, so
opening an address directly or calling the API gives nobody more.

| Page | Needed permission | Built-in policies that have it |
|---|---|---|
| Buckets, My access keys, My account | `console:Login` | all for people |
| Overview, Cluster | `admin:ServerInfo` | `StorageAdmin`, `SecurityAudit`, `Diagnostics`, `ConsoleAdmin` |
| Targets | `admin:ManageConfig` | `StorageAdmin`, `ConsoleAdmin` |
| Users, Security center, Sessions | `iam:ListUsers` | `IamAdmin`, `SecurityAudit`, `ConsoleAdmin` |
| Groups | `iam:ListGroups` | the same |
| Policies | `iam:ListPolicies` | the same |
| Policy simulator | `iam:SimulatePolicy` | the same |
| All access keys | `iam:ListAccessKeys` | the same |
| Single sign-on (OIDC) | `admin:ConfigureIdentity` | `ConsoleAdmin` only |

**Nobody can hand out administrative rights that they lack.** Attaching a
policy, changing one, adding somebody to a group, mapping a group of an identity
provider, creating a key for somebody or resetting a password is refused if it
would give away an `iam:*` or `admin:*` right that the caller does not have. An
`IamAdmin` can therefore not become a `ConsoleAdmin`, nor take over the account
of one. Refused attempts are in the audit log as `iam.denied` with the reason
`escalation`. Rights to objects (`s3:*`) are not compared: whoever manages users
may give access to data, also to themselves, so treat `IamAdmin` as a trusted role.

A sensible start: keep root for emergencies, give one or two people
`ConsoleAdmin`, and everybody else the narrowest policy that is enough, through
groups.

## Writing policies

Policies use the JSON format known from AWS:

```json
{
  "Version": "2012-10-17",
  "Statement": [
    {
      "Sid": "OwnFolder",
      "Effect": "Allow",
      "Action": ["s3:GetObject", "s3:PutObject", "s3:DeleteObject"],
      "Resource": "arn:noglobe:s3:::shared/home/${aws:username}/*"
    },
    {
      "Sid": "ListOwnFolder",
      "Effect": "Allow",
      "Action": "s3:ListBucket",
      "Resource": "arn:noglobe:s3:::shared",
      "Condition": { "StringLike": { "s3:prefix": "home/${aws:username}/*" } }
    },
    {
      "Sid": "OfficeOnly",
      "Effect": "Deny",
      "Action": "s3:*",
      "Resource": "*",
      "Condition": { "NotIpAddress": { "aws:SourceIp": "10.0.0.0/8" } }
    }
  ]
}
```

Rules, in this order:

1. Any matching `Deny` wins.
2. Otherwise one matching `Allow` is enough, from a user, group or bucket policy.
3. Otherwise the request is refused.

`arn:aws:s3:::` is accepted and treated as `arn:noglobe:s3:::`, so existing S3
policies can be pasted in. Unknown actions, conditions or fields are errors,
never ignored: a policy that cannot be understood is not saved.

### Resources

| Resource | Meaning |
|---|---|
| `arn:noglobe:s3:::BUCKET` | the bucket (listing, settings) |
| `arn:noglobe:s3:::BUCKET/KEY` | objects; `*` and `?` are wildcards |
| `arn:noglobe:iam:::user/NAME`, `group/NAME`, `policy/NAME` | identities |
| `arn:noglobe:admin:::cluster` | the deployment |

### Conditions

Keys: `aws:username`, `aws:SourceIp`, `aws:SecureTransport`, `aws:CurrentTime`,
`aws:EpochTime`, `aws:MultiFactorAuthPresent`, `aws:UserAgent`, `aws:Referer`,
`s3:prefix`, `s3:delimiter`, `s3:max-keys`, `s3:VersionId`,
`s3:x-amz-server-side-encryption`, `s3:ExistingObjectTag/NAME` (tags the object
has), `s3:RequestObjectTag/NAME` and `s3:RequestObjectTagKeys` (tags a request sets).

This allows reading only what is tagged as public:

```json
{
  "Version": "2012-10-17",
  "Statement": [{
    "Effect": "Allow",
    "Action": "s3:GetObject",
    "Resource": "arn:noglobe:s3:::photos/*",
    "Condition": { "StringEquals": { "s3:ExistingObjectTag/visibility": "public" } }
  }]
}
```

Whoever may change tags (`s3:PutObjectTagging`) can then change who may read.

The policy editor in the console lists all actions and operators and checks the
document while you type.

## Bucket policies

Set on the bucket's **Access policy** tab or with `PutBucketPolicy`. They need a
`Principal`: `"*"` for every signed-in user (in a `Deny` also for visitors of
[public files](Buckets-and-objects.md#public-files)), or
`{"AWS": "arn:noglobe:iam:::user/anna"}`.

## Testing

**Policy simulator** in the console answers "may this user do that?" and shows
which statement decided. It uses the same code as real requests.
