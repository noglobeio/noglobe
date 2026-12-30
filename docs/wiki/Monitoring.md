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

Worth an alert: `noglobe_cluster_nodes_online < noglobe_cluster_voters` for
five minutes, `noglobe_repair_queue_chunks > 0` for an hour, `noglobe_events_waiting` that keeps
growing, any `noglobe_scrub_lost_chunks` or `noglobe_scrub_stopped_disks`, a rising share of
`status=~"5.."`, and `noglobe_disk_free_bytes / noglobe_disk_size_bytes < 0.2`.

Less than 14 days until the certificate ends. Tools like certbot renew it earlier, so this means
that something is wrong with them:

```yaml
- alert: NoglobeCertificateEnds
  expr: noglobe_tls_certificate_not_after_seconds - time() < 14 * 86400
```

Somebody may be guessing passwords, or an application lost its rights:

```yaml
groups:
  - name: noglobe-access
    rules:
      - alert: NoglobeManyFailedSignIns
        expr: sum(increase(noglobe_sign_ins_total{result="failure"}[10m])) > 20
      - alert: NoglobeAccountLocked
        expr: sum(increase(noglobe_accounts_locked_total[10m])) > 0
      - alert: NoglobeManyRefusedRequests
        expr: sum by (service) (rate(noglobe_requests_denied_total[10m])) > 1
        for: 10m
```

Who it was is in the audit log.

## Logs and audit

Logs go to standard error, as text or, with `format = "json"` in `[log]`, one JSON
object per line. Security-relevant events have the target `audit`: sign-ins and
failures, changes to users, keys and policies, refused requests, created and
deleted buckets, lost disks and removed nodes. Passwords, secret keys and
tokens are never logged.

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
