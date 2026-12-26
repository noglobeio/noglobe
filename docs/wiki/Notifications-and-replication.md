# Notifications and replication

A bucket can tell another program about its changes, and it can copy its objects
to a bucket on another S3 server. Both work the same way: an administrator adds a
**target**, and whoever manages the bucket adds a **rule** that names it.

## Targets

On the **Targets** page of the console, or with the
[management API](Console-API.md#notifications-and-replication):

| Kind | Needs |
|---|---|
| Web hook | an address that receives `POST` requests, and a signing secret if you want one |
| S3 server | address, region, access key and secret key: another noglobe, or another S3 server that accepts path-style addresses |

**Test** sends a test message or signs in at the server. Only users with
`admin:ManageConfig` can add targets, because the server sends requests to these
addresses. Secrets are stored encrypted and never shown again.

Replication is tested between noglobe servers. With another product as the target, try it
with your own data first.

A server with a certificate of a private authority needs that authority's
certificate in PEM format.

## Notifications

Rules are on the bucket's **Replication & events** tab, or in
`PutBucketNotificationConfiguration` with the target as the queue
`arn:noglobe:sqs:::NAME`:

```sh
aws --profile noglobe s3api put-bucket-notification-configuration --bucket photos \
  --notification-configuration '{"QueueConfigurations": [{
    "Id": "thumbnails", "QueueArn": "arn:noglobe:sqs:::image-service",
    "Events": ["s3:ObjectCreated:*"],
    "Filter": {"Key": {"FilterRules": [{"Name": "suffix", "Value": ".jpg"}]}}}]}'
```

Events: `s3:ObjectCreated:` with `Put`, `Copy` or `CompleteMultipartUpload`,
`s3:ObjectRemoved:` with `Delete` or `DeleteMarkerCreated`,
`s3:LifecycleExpiration:` with the same two, `s3:ObjectTagging:` with `Put` or
`Delete`. A `*` stands for all of a group.

The receiver gets the JSON that Amazon S3 sends (`Records[].eventName`,
`.s3.bucket.name`, `.s3.object.key`, encoded as in an address). It confirms with
any status from 200 to 299.

**Check the signature** if you set a secret. The header is
`X-Noglobe-Signature: t=TIME,v1=HEX`, where `HEX` is the HMAC-SHA-256 of
`TIME.BODY` with the secret as the key:

```python
import hashlib, hmac, time

def genuine(header: str, body: bytes, secret: bytes) -> bool:
    part = dict(p.split("=", 1) for p in header.split(","))
    want = hmac.new(secret, part["t"].encode() + b"." + body, hashlib.sha256)
    return hmac.compare_digest(want.hexdigest(), part["v1"]) and abs(time.time() - int(part["t"])) < 300
```

What to expect:

- An event exists exactly if its change does, also when a server fails in between.
- It can arrive more than once. `s3.object.sequencer` tells which of two events
  for the same key is the newer one.
- If the receiver does not answer, noglobe tries again for up to seven days. The
  console shows how many events wait and why.
- A queue holds a million events. More are dropped and counted.

## Replication

Copies new objects, new versions, tags and, if you want, deletions. Turn on
versioning in both buckets, and create the target bucket first. With the AWS CLI
the destination is `arn:noglobe:replication:::TARGET/BUCKET`:

```sh
aws --profile noglobe s3api put-bucket-replication --bucket photos \
  --replication-configuration '{"Role": "", "Rules": [{
    "ID": "offsite", "Priority": 1, "Status": "Enabled", "Filter": {"Prefix": ""},
    "DeleteMarkerReplication": {"Status": "Enabled"},
    "ExistingObjectReplication": {"Status": "Enabled"},
    "Destination": {"Bucket": "arn:noglobe:replication:::site-b/photos"}}]}'
```

- **It is asynchronous.** A write is confirmed before the copy has left. If a site is
  destroyed, the last seconds are lost.
- **Deleting a version for good is never repeated** on the other side, nor the
  removal of old versions by lifecycle rules. This protects against mistakes, but the
  other bucket needs its own rules for old versions.
- **Two sites can replicate to each other.** Copies do not travel back. If both
  sites change the same key at the same moment, they can differ until its next write.
- **Copy all again** compares the whole bucket and sends what is missing.
- Objects are decrypted, sent, and encrypted by the other side with its own keys, so
  use HTTPS between sites. Objects encrypted with a
  [key of the client](Buckets-and-objects.md#with-a-key-of-your-own-sse-c) are not copied.

Replication is not a backup: a wrong overwrite is replicated as well. Versioning
keeps the old state on both sides.
