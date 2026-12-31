# Monitoring

The `[admin]` listener (default `127.0.0.1:9001`) serves, without sign-in:

| Path | Use |
|---|---|
| `/health/live` | the process runs |
| `/health/ready` | it accepts requests; false while starting and stopping |
| `/metrics` | OpenMetrics for Prometheus |
| `/v1/info` | version, cluster ID, disks |

Keep this port private. The two health paths also exist on the S3 port under
`/_noglobe/health/`.

## Metrics

| Metric | Meaning |
|---|---|
| `noglobe_build_info` | version |
| `noglobe_disk_info` | disks and the state of their superblocks |
| `noglobe_disk_free_bytes{disk_id}`, `noglobe_disk_size_bytes{disk_id}` | space on each disk of this node |
| `noglobe_disk_accepts_data{disk_id}` | 0 if a disk has [too little space](Disks-and-file-systems.md#when-a-disk-is-full) for new data |
| `noglobe_s3_requests_total{status}` | S3 requests by HTTP status |
| `noglobe_s3_request_duration_seconds{method}` | histogram: time until the answer starts |
| `noglobe_s3_received_bytes_total`, `noglobe_s3_sent_bytes_total` | bytes in the bodies of S3 requests and answers, counted as they pass; of a download that is cut off, only what was sent |
| `noglobe_sign_ins_total{result}` | sign-ins to the console: `success` when all steps are done, `failure`, or `locked` for the right password of a locked account |
| `noglobe_accounts_locked_total` | how often an account was locked after too many failures |
| `noglobe_requests_denied_total{service}` | requests without the permission they need: `s3` for buckets and objects, `iam` for users and administration |
| `noglobe_cluster_nodes_online`, `noglobe_cluster_voters` | reachable members, all members |
| `noglobe_cluster_has_leader` | 1 if this node knows a leader |
| `noglobe_tls_certificate_not_after_seconds` | when the TLS certificate that is served now ends, as Unix time; missing without TLS |
| `noglobe_repair_queue_chunks` | chunks with fewer copies than wanted (counted up to 1000) |
| `noglobe_events_waiting`, `noglobe_events_lost` | notifications and replication events not sent yet; events dropped because a queue was full |
| `noglobe_scrub_lost_chunks`, `noglobe_scrub_stopped_disks` | result of the last [check of all data](Backup-and-recovery.md): damage without a good copy, disks it gave up on |

```yaml
scrape_configs:
  - job_name: noglobe
    static_configs:
      - targets: ["storage1:9001", "storage2:9001", "storage3:9001"]
```

A dashboard for Grafana is in
[`deploy/grafana/noglobe.json`](https://github.com/noglobeio/noglobe/blob/main/deploy/grafana/noglobe.json):
requests and errors, response times, space on each disk, nodes and leader, repairs, events and
sign-ins. In Grafana, choose **Dashboards → New → Import**, upload the file and pick your
Prometheus at the top.

Worth an alert, and ready to use in
[`deploy/prometheus/alerts.yaml`](https://github.com/noglobeio/noglobe/blob/main/deploy/prometheus/alerts.yaml)
together with what to do:

- `noglobe_cluster_nodes_online < noglobe_cluster_voters` for five minutes
- `noglobe_repair_queue_chunks > 0` for an hour
- any `noglobe_scrub_lost_chunks` or `noglobe_scrub_stopped_disks`
- `noglobe_events_waiting` that keeps growing
- a rising share of `status=~"5.."`
- `noglobe_disk_free_bytes / noglobe_disk_size_bytes < 0.2`, or a disk that takes no data
- a certificate that ends in less than 14 days:
  `noglobe_tls_certificate_not_after_seconds - time() < 14 * 86400`
- many failed sign-ins, for example
  `sum(increase(noglobe_sign_ins_total{result="failure"}[10m])) > 20`, and locked accounts
- many refused requests: `sum by (service) (rate(noglobe_requests_denied_total[10m])) > 1`

## Logs and audit

Logs go to standard error, as text or, with `format = "json"` in `[log]`, one JSON
object per line. Security-relevant events have the target `audit`: sign-ins and
failures, changes to users, keys and policies, refused requests, created and
deleted buckets, lost disks and removed nodes. Passwords, secret keys and
tokens are never logged.

### Audit events

Every line has the time, the level and the target `audit`; `event` says what happened. The other
fields are in the table. `user` is who did it. `via` is `console` for the console and the management
API, and missing for the S3 API. `ip` appears as `Some(203.0.113.9)`, or `None` if it is not known.

```json
{"timestamp":"2027-01-04T09:12:44.120385Z","level":"INFO","fields":{"event":"s3.denied","user":"web-shop","action":"PutObject","resource":"arn:noglobe:s3:::photos/2026/cat.jpg","ip":"Some(203.0.113.9)","request_id":"01942f6b7c1a7d03b1f4a52d8a5e9c10"},"target":"audit"}
```

**Signing in**

| Event | When | Fields |
|---|---|---|
| `auth.login.password_ok` | the password was right; a second factor may still be asked for | `user`, `ip` |
| `auth.login.sso_ok` | an identity provider confirmed who it is; a second factor may still be asked for | `user`, `provider`, `ip` |
| `auth.login.success` | the second factor was right too | `user`, `ip`, `recovery`: with a recovery code |
| `auth.login.failure` | wrong name or password, or a disabled user | `user`: as typed, `ip` |
| `auth.login.locked` | the password was right, but the account is locked | `user`, `ip` |
| `auth.login.denied` | the user may not use the console | `user`, `ip` |
| `auth.account.locked` | an account is locked after too many failures | `user` |
| `auth.mfa.failure` | wrong second factor | `user`, `ip` |
| `auth.mfa.enrolled` | a second factor was set up | `user`, `ip` |
| `auth.password.changed` | somebody changed their own password | `user`, `ip` |
| `auth.logout` | somebody signed out | `user` |
| `auth.sso.failure` | a sign-in through an identity provider failed | `provider`, `reason`, `detail`, `ip` |
| `auth.sso.unavailable` | an identity provider cannot be reached | `provider`, `error` |

**Users and permissions**

| Event | When | Fields |
|---|---|---|
| `iam.change` | users, groups, policies, access keys, sessions or identity providers were changed | `user`, `command`: for example `CreateUser`, `AttachPolicy` or `DeleteAccessKey`. For a user made at the first single sign-on, `user` is the new one, with `provider` and `source` = `sso` |
| `iam.identity_provider` | an identity provider is about to be saved; `iam.change` follows if it was | `user`, `provider`, `issuer`, `enabled`, `create`: it is new |
| `iam.denied` | an administrative action was refused | `user`, `action`, `resource`, and `reason`: `key` for an access key without such rights, `mfa` without a second factor, `escalation` for giving rights one does not have (without `resource`); missing if no policy allows it |

**Buckets**

| Event | When | Fields |
|---|---|---|
| `s3.denied` | a request for a bucket or an object was refused | `user`: empty for visitors, `action`, `resource`, `ip`, and `request_id` or `via` |
| `s3.bucket.create` | a bucket was made | `user`, `bucket`, `locked`: with object lock |
| `s3.bucket.delete` | a bucket was deleted | `user`, `bucket` |
| `s3.bucket.policy.put`, `s3.bucket.policy.delete` | its policy was set or removed | `user`, `bucket` |
| `s3.bucket.versioning.put` | versioning was switched on or off | `user`, `bucket`, `via` |
| `s3.bucket.encryption.put`, `s3.bucket.encryption.delete` | default encryption was changed | `user`, `bucket`, `via` |
| `s3.bucket.lifecycle.put`, `s3.bucket.lifecycle.delete` | lifecycle rules were changed | `user`, `bucket`, `via` |
| `s3.bucket.object_lock.put` | the default of object lock was changed | `user`, `bucket`, `via` |
| `s3.bucket.tags.put`, `s3.bucket.tags.delete` | tags of the bucket were changed | `user`, `bucket`, `via` |
| `s3.bucket.cors.put`, `s3.bucket.cors.delete` | CORS rules were changed | `user`, `bucket`, `via` |
| `s3.bucket.notification.put` | notifications were changed | `user`, `bucket`, `via` |
| `s3.bucket.replication.put`, `s3.bucket.replication.delete` | replication was changed | `user`, `bucket`, `via` |
| `s3.bucket.replication.sync` | existing objects are to be replicated too | `user`, `bucket`, `via` |
| `s3.bucket.public-access-block.put`, `s3.bucket.public-access-block.delete` | the public access block was changed | `user`, `bucket` |
| `lifecycle.expired` | lifecycle rules deleted something | `bucket`, `versions`, `uploads`: how many |

**Objects and sharing**

Uploads and downloads are not audit events; the [access log](#access-log) has them.

| Event | When | Fields |
|---|---|---|
| `s3.object.delete` | an object was deleted, or got a delete marker | `user`, `bucket`, `key` |
| `s3.object.version.delete` | one version was deleted for good | `user`, `bucket`, `key`, `version`, `bypass`: despite a lock in governance mode |
| `s3.object.version.restore` | an old version was made the current one | `user`, `bucket`, `key`, `version` |
| `s3.object.tags` | tags of an object were changed | `user`, `bucket`, `key`, `tags`: how many it has now |
| `s3.object.retention.put`, `s3.object.legal_hold.put` | the lock of an object was changed | `user`, `bucket`, `key` |
| `s3.public.put` | a bucket, a folder or an object was made public or private | `user`, `bucket`, `path`: empty for all of the bucket, `public`, `via` |
| `s3.link.create` | a link was made | `user`, `bucket`, `key`, `id`, `expires`: Unix time, `via` |
| `s3.link.end` | a link was ended early | `user`, `bucket`, `key`, `id`, `via` |
| `object.expired` | objects were deleted because their time was over | `bucket`, `count` |

**Server, cluster and disks**

| Event | When | Fields |
|---|---|---|
| `admin.target.put` | a target for notifications or replication was saved | `user`, `name`, `url` |
| `admin.target.delete` | a target was deleted | `user`, `name` |
| `cluster.rebalance` | moving data to new disks was started or stopped | `user`, `change`: `start` or `stop` |
| `cluster.scrub` | a check of all data was started by hand | `user`, `disks`: how many |
| `cluster.disk.lost` | a disk was declared lost | `user`, `disk` |
| `cluster.node.remove` | a node was removed from the cluster | `user`, `node` |
| `disk.format` | a disk was formatted, by `noglobe` and not the server | `path`, `disk_id`, `cluster_id` |
| `disk.upgrade` | the format of a disk was raised to that of a new version | `path`, `from`, `to` |
| `chunk.quarantine` | a damaged chunk was put aside, never deleted | `chunk_id`, `disk_id`, `reason`, `to` |

### Access log

With `access = true` in `[log]`, every S3 request leaves one line with the target `access`, written
when the answer has been sent or the client has gone away. It is off by default, because a busy
server writes many of them. The console is not in it.

| Field | |
|---|---|
| `request_id` | the one the client got as `x-amz-request-id` |
| `method`, `bucket`, `key` | what was asked for; keys are quoted, with line breaks as `\n` |
| `status` | HTTP status; missing if the client went away before the answer |
| `duration_ms` | until the last byte |
| `received`, `sent` | bytes of the bodies that really passed |
| `user`, `access_key` | who signed it, with the ID of the key; missing if nobody did, or if the signature was wrong |
| `ip` | address of the client; behind a proxy, set [`trusted_proxies`](Configuration.md#behind-a-reverse-proxy) |

```json
{"timestamp":"2027-01-04T09:12:44.120385Z","level":"INFO","fields":{"request_id":"01942f6b7c1a7d03b1f4a52d8a5e9c10","method":"GET","bucket":"photos","key":"2026/cat.jpg","status":200,"duration_ms":12,"received":0,"sent":482113,"user":"web-shop","access_key":"NKEXAMPLE","ip":"203.0.113.9"},"target":"access"}
```

Signatures, tokens of links and the `Authorization` header are never in it: the query of an address
is left out altogether.
