# Troubleshooting

| What you see | Reason and remedy |
|---|---|
| `SignatureDoesNotMatch` | Wrong secret key, or a proxy changed the `Host` header or the path. Pass both unchanged |
| `RequestTimeTooSkewed` | The client's clock is off by more than 15 minutes |
| `AuthorizationHeaderMalformed`, wrong region | The client signs with another region than `[s3] region` |
| `InvalidRequest` about signature version 2 | Set the client to version 4; in boto3 `signature_version="s3v4"` |
| The bucket name appears as `bucket.host` and cannot be resolved, or every bucket looks empty | Switch on path-style addressing, or give [each bucket a host](Configuration.md#a-host-for-each-bucket) |
| Presigned addresses fail with `SignatureDoesNotMatch`, everything else works | They were made for another host name than the one they are opened with; see [Clients](Clients.md#any-s3-client) |
| `InvalidAccessKeyId` | The key does not exist here, or belongs to another deployment |
| `AccessDenied` for something that should work | Ask the **Policy simulator** |
| `501 NotImplemented` | See [S3 API](S3-API.md#not-implemented) |
| "The console needs TLS" | Set a certificate, or `console_without_tls` behind a proxy; see [Configuration](Configuration.md#tls) |
| Sign-in works but you are signed out at once | The cookie needs HTTPS or `localhost`. Safari may refuse it on `http://localhost`; use another browser or TLS |
| The service does not start and says that a condition is not met | There is no `/etc/noglobe/noglobe.toml` yet; run [`noglobe setup`](Installation.md#linux) |
| "disk is locked by another process" | Another server still uses this disk |
| "waiting for the cluster" in the log | A new node must be reachable by the leader; a restarted one needs a majority. Check port 9100 and the certificates |
| `503` from every node | No majority; see [Cluster](Cluster.md#if-the-majority-is-lost) |
| `507 InsufficientStorage` | Too little space is left; see [When a disk is full](Disks-and-file-systems.md#when-a-disk-is-full) |
| Disk space is not freed after deleting | Large objects are removed after 24 hours; [`keep_deleted_hours`](Configuration.md#storage) shortens this |

Still stuck? Include the `x-amz-request-id` of a failing request and the log
lines around it in your report, without keys or passwords.
