# Console API

Everything the console does goes through this HTTP API, so all of it can be
scripted. Base address: `https://HOST/_noglobe/v1`. Requests and responses are
JSON; times are Unix seconds.

A machine-readable description is in
[`docs/api/openapi.json`](../api/openapi.json). A test compares it with the
server's routes.

> The API may still change between versions until 1.0. For storing and reading
> objects, applications should use the [S3 API](S3-API.md).

Libraries for [JavaScript](https://github.com/noglobeio/noglobe-js),
[Python](https://github.com/noglobeio/noglobe-python),
[Go](https://github.com/noglobeio/noglobe-go),
[Rust](https://github.com/noglobeio/noglobe-rust),
[Java](https://github.com/noglobeio/noglobe-java) (also for Kotlin),
[C#](https://github.com/noglobeio/noglobe-csharp),
[PHP](https://github.com/noglobeio/noglobe-php),
[Ruby](https://github.com/noglobeio/noglobe-ruby) and
[Swift](https://github.com/noglobeio/noglobe-swift) wrap every call and take care of
signing in, the second factor and the tokens. The rest of this page is for other
languages.

## Signing in

The API uses the same session as the browser: a cookie, plus a token for
changes.

1. `POST /auth/login` with `{"user", "password"}`. The answer has `status`
   (`ok`, `mfa_required` or `mfa_enrollment_required`) and `csrf_token`, and
   sets the session cookie.
2. If a second factor is needed: `POST /auth/mfa` with `{"code"}` or
   `{"recovery_code"}`. It returns a **new** cookie and token.
3. Send the cookie with each request. Every `POST`, `PUT` and `DELETE` also
   needs the headers `X-CSRF-Token` and `Origin` (the server's own address).

```sh
HOST=https://storage.example.com; API=$HOST/_noglobe/v1
login=$(curl -sf -c jar -H "Origin: $HOST" -H 'Content-Type: application/json' \
  -d '{"user":"anna","password":"..."}' $API/auth/login)
csrf=$(jq -r .csrf_token <<< "$login")

# only if status is mfa_required
login=$(curl -sf -b jar -c jar -H "Origin: $HOST" -H "X-CSRF-Token: $csrf" \
  -H 'Content-Type: application/json' -d '{"code":"123456"}' $API/auth/mfa)
csrf=$(jq -r .csrf_token <<< "$login")

curl -sf -b jar $API/buckets
curl -sf -b jar -H "Origin: $HOST" -H "X-CSRF-Token: $csrf" \
  -H 'Content-Type: application/json' -d '{"name":"photos"}' $API/buckets
```

Administrative calls need a session with two-factor authentication.

## Sign-in and account

| Request | Body | Result |
|---|---|---|
| `POST /auth/login` | `user`, `password` | session |
| `POST /auth/mfa` | `code` or `recovery_code` | full session |
| `POST /auth/mfa/enroll/start` | `current_password` | `secret`, `otpauth_uri`, `enrollment_token` |
| `POST /auth/mfa/enroll/finish` | `enrollment_token`, `code` | `recovery_codes`, shown once |
| `GET /auth/session` | | who is signed in; `permissions` lists what they may administer |
| `POST /auth/password` | `current_password`, `new_password` | other sessions end |
| `POST /auth/logout` | | |
| `GET /auth/providers` | | providers offered on the sign-in page |

## Buckets and objects

The permissions are those of the matching S3 operations.

| Request | Parameters | Result |
|---|---|---|
| `GET /buckets` | | `buckets` with `objects` and `bytes`; `can_create` |
| `POST /buckets` | `name` | 201 |
| `GET /buckets/{bucket}` | | usage, copies, and what the caller `can` do |
| `DELETE /buckets/{bucket}` | | must be empty |
| `GET`, `PUT`, `DELETE /buckets/{bucket}/policy` | `document` (a string) | bucket policy |
| `GET /buckets/{bucket}/objects` | `?prefix=&after=` | one folder level, 200 entries a page |
| `GET /buckets/{bucket}/object` | `?key=` | details of one object |
| `PUT /buckets/{bucket}/object` | `?key=&overwrite=true`, body = content | `etag`; 409 `ObjectExists` without `overwrite` |
| `GET /buckets/{bucket}/download` | `?key=` | the content as a file |
| `GET /buckets/{bucket}/preview` | `?key=` | the content for safe display |
| `POST /buckets/{bucket}/delete` | `keys` or `prefix` | up to 500 per call; repeat while told that more is left |
| `GET /buckets/{bucket}/versions` | `?key=` | versions of one object, newest first |
| `POST /buckets/{bucket}/versions` | `key`, `id`, `action`: `restore` or `delete` | restoring writes the version again as the current one |
| `GET /buckets/{bucket}/deleted` | `?prefix=&after=` | objects hidden by a delete marker |
| `POST /buckets/{bucket}/undelete` | `key`, `id` of the marker | bring one back |
| `PUT /buckets/{bucket}/versioning`, `/encryption` | `enabled` | |
| `PUT /buckets/{bucket}/object-lock` | `default`: `null`, or `mode`, `period`, `years` | cannot be turned off |
| `GET`, `PUT /buckets/{bucket}/lifecycle` | `rules` | an empty list removes them |
| `PUT /buckets/{bucket}/tags` | `tags` | replaces all of them; `GET /buckets/{bucket}` returns them |
| `PUT /buckets/{bucket}/object/tags` | `?key=`, `tags` | the same for an object |
| `PUT /buckets/{bucket}/cors` | `rules`: `origins`, `methods`, `headers`, `expose`, `max_age` | an empty list removes them |
| `GET /buckets/{bucket}/uploads` | | unfinished multipart uploads |
| `DELETE /buckets/{bucket}/uploads` | `?key=&id=` | abort one |

## Notifications and replication

What the fields mean: [Notifications and replication](Notifications-and-replication.md).

| Request | Parameters | Result |
|---|---|---|
| `GET`, `PUT /buckets/{bucket}/notifications` | `rules`: `id`, `target`, `events`, `prefix`, `suffix` | each rule with its `queue`; `targets` to choose from |
| `GET`, `PUT /buckets/{bucket}/replication` | `rules`: `id`, `enabled`, `target`, `bucket`, `prefix`, `deletes`, `existing` | the same |
| `POST /buckets/{bucket}/replication/sync` | `id` of the rule | send all that the other side does not have |
| `GET`, `POST /admin/targets` | `name`, `kind`, `url`, `region`, `access_key`, `secret`, `ca` | `admin:ManageConfig` |
| `PUT`, `DELETE /admin/targets/{name}` | the same without `name` | without `secret`, the old one stays; a target in use cannot be deleted |
| `POST /admin/targets/{name}/test` | | `ok`, or `message` |

`PUT` replaces all rules. Rules can be sent back as they were read; `queue` is ignored.

## Users, groups, keys, policies

| Request | Body | Permission |
|---|---|---|
| `GET /iam/users` | | `iam:ListUsers` |
| `POST /iam/users` | `name`, `password`, `policies`, `groups` | `iam:CreateUser` |
| `GET`, `DELETE /iam/users/{name}` | | `iam:GetUser`, `iam:DeleteUser` |
| `POST /iam/users/{name}/status` | `status`: `active` or `disabled` | |
| `POST /iam/users/{name}/password` | `password` | |
| `POST /iam/users/{name}/mfa/reset` | | |
| `POST /iam/users/{name}/policies` | `policy` | attach a policy |
| `DELETE /iam/users/{name}/policies/{policy}` | | detach it |
| `GET /iam/users/{name}/keys` | | `iam:ListAccessKeys`, or your own |
| `POST /iam/users/{name}/keys` | `description`, `expires_in_days`, `policy` | returns `secret_key` once |
| `POST /iam/keys/{id}/status` | `status`: `active` or `inactive` | |
| `DELETE /iam/keys/{id}` | | |
| `GET /iam/users/{name}/sessions` | | |
| `DELETE /iam/sessions/{id}` | | |
| `GET`, `POST /iam/groups` | `name` | |
| `GET`, `DELETE /iam/groups/{name}` | | |
| `POST /iam/groups/{name}/members`, `DELETE .../members/{user}` | `user` | |
| `POST /iam/groups/{name}/policies`, `DELETE .../policies/{policy}` | `policy` | |
| `GET`, `POST /iam/policies` | `name`, `document` (a string) | |
| `GET`, `DELETE /iam/policies/{name}` | | |
| `POST /iam/policy-check` | `document` | `valid`, or `path` and `message` |
| `GET /iam/policy-catalogue` | | all actions, conditions and operators |
| `POST /iam/simulate` | `user`, `action`, `resource`, `context` | `allowed`, `reason`, `matched` |

## Single sign-on

`GET`, `POST /iam/identity-providers`; `GET`, `PUT`, `DELETE
/iam/identity-providers/{id}`; `POST /iam/identity-provider-test`. All need
`admin:ConfigureIdentity`. Fields are explained in
[Single sign-on](Single-sign-on.md).

## Security and cluster

| Request | Result | Permission |
|---|---|---|
| `GET /security/overview` | findings for the security center | `iam:ListUsers` |
| `GET /security/keys` | every access key | `iam:ListAccessKeys` |
| `GET /security/sessions` | every open session | `iam:ListUsers` |
| `GET /system/info` | version and disks of this node | `admin:ServerInfo` |
| `GET /cluster` | nodes, leader, disks, repairs | `admin:ServerInfo` |
| `POST /cluster/scrub` | check all stored data now | `admin:ManageDisks` |
| `POST /cluster/rebalance` with `running` | start or stop moving data to new disks and nodes | `admin:ManageDisks` |
| `POST /cluster/lost-disks` with `disk_id` | forget the copies on a missing disk | `admin:ManageDisks` |
| `DELETE /cluster/nodes/{id}` | remove a stopped node | `admin:ManageTopology` |

The last two refuse disks and nodes that are online.

## Errors

```json
{ "error": "AccessDenied", "message": "iam:CreateUser is not allowed on arn:noglobe:iam:::user/max" }
```

| Status | Meaning |
|---|---|
| 400 | the request is wrong; `message` says why |
| 401 | not signed in, or the session has ended |
| 403 | not permitted, missing CSRF token, or `MfaEnrollmentRequired` |
| 404, 409 | does not exist; conflicts with the current state |
| 429 | too many failed sign-ins; see `Retry-After` |
| 503 | not bootstrapped, or the cluster has no majority |

## Health

Without sign-in, on the S3 port: `GET /_noglobe/health/live` and
`GET /_noglobe/health/ready`. Load balancers should use the second one.
