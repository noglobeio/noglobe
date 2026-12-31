# S3 API

**Endpoint:** `http://HOST:9000`, or `https://` with a [certificate](Configuration.md#tls). The port is
`[s3] listen` in the configuration; [all ports](Configuration.md#ports-and-addresses). The region is
`us-east-1` unless you change it. Path style (`https://host/BUCKET/KEY`) always works; `https://BUCKET.host/KEY` after [a setting](Configuration.md#a-host-for-each-bucket).

What is not listed here is answered with `501 NotImplemented`; noglobe never
accepts a setting and then ignores it.

## Signing

| | |
|---|---|
| Signature version 4, `Authorization` header | yes |
| Presigned addresses | yes; `GET` and `HEAD` up to 366 days, others up to 7 |
| Signed and unsigned streaming (`aws-chunked`), with trailing checksums | yes |
| `UNSIGNED-PAYLOAD` | yes |
| Signature version 2, version 4A, POST policies | no |
| Requests without a signature | only `GET` and `HEAD` of objects that were [made public](Buckets-and-objects.md#public-files) in the console, or with a [link](Buckets-and-objects.md#links) |
| Temporary credentials (STS) | no |

## Service and buckets

| Operation | Request | Permission |
|---|---|---|
| ListBuckets | `GET /` | `s3:ListAllMyBuckets`; without it, only buckets the caller may list |
| CreateBucket | `PUT /B` | `s3:CreateBucket`, with tags also `s3:PutBucketTagging` |
| HeadBucket | `HEAD /B` | `s3:ListBucket` |
| DeleteBucket (must be empty) | `DELETE /B` | `s3:DeleteBucket` |
| GetBucketLocation | `GET /B?location` | `s3:GetBucketLocation` |
| Get / PutBucketVersioning | `?versioning` | `s3:GetBucketVersioning`, `s3:PutBucketVersioning` |
| ListObjectVersions | `GET /B?versions` | `s3:ListBucketVersions` |
| Get / PutObjectLockConfiguration | `?object-lock` | `s3:GetBucketObjectLockConfiguration`, `s3:PutBucketObjectLockConfiguration` |
| Get / Put / DeleteBucketLifecycleConfiguration | `?lifecycle` | `s3:GetLifecycleConfiguration`, `s3:PutLifecycleConfiguration` |
| Get / Put / DeleteBucketEncryption (`AES256`) | `?encryption` | `s3:GetEncryptionConfiguration`, `s3:PutEncryptionConfiguration` |
| Get / Put / DeleteBucketPolicy | `?policy` | `s3:GetBucketPolicy`, `s3:PutBucketPolicy`, `s3:DeleteBucketPolicy` |
| Get / Put / DeletePublicAccessBlock | `?publicAccessBlock` | `s3:GetBucketPublicAccessBlock`, `s3:PutBucketPublicAccessBlock` |
| GetBucketPolicyStatus | `GET /B?policyStatus` | `s3:GetBucketPolicyStatus` |
| Get / Put / DeleteBucketTagging | `?tagging` | `s3:GetBucketTagging`, `s3:PutBucketTagging` |
| Get / Put / DeleteBucketCors | `?cors` | `s3:GetBucketCors`, `s3:PutBucketCors` |
| Get / PutBucketNotificationConfiguration (queues only) | `?notification` | `s3:GetBucketNotification`, `s3:PutBucketNotification` |
| Get / Put / DeleteBucketReplication | `?replication` | `s3:GetReplicationConfiguration`, `s3:PutReplicationConfiguration` |
| ListObjectsV2, ListObjects | `GET /B?list-type=2`, `GET /B` | `s3:ListBucket` |
| ListMultipartUploads (no delimiter) | `GET /B?uploads` | `s3:ListBucketMultipartUploads` |
| DeleteObjects (up to 1000) | `POST /B?delete` | `s3:DeleteObject` for each key |

## Objects

| Operation | Request | Permission |
|---|---|---|
| PutObject | `PUT /B/K` | `s3:PutObject` |
| GetObject, HeadObject | `GET`, `HEAD /B/K` | `s3:GetObject` |
| GetObjectAttributes (`x-amz-object-attributes`) | `GET /B/K?attributes` | `s3:GetObject` |
| DeleteObject | `DELETE /B/K` | `s3:DeleteObject` |
| One version of an object | the same with `?versionId=` | `s3:GetObjectVersion`, `s3:DeleteObjectVersion` |
| Get / PutObjectRetention | `?retention` | `s3:GetObjectRetention`, `s3:PutObjectRetention`; to shorten governance also `s3:BypassGovernanceRetention` |
| Get / PutObjectLegalHold | `?legal-hold` | `s3:GetObjectLegalHold`, `s3:PutObjectLegalHold` |
| Get / Put / DeleteObjectTagging | `?tagging` | `s3:GetObjectTagging`, `s3:PutObjectTagging`, `s3:DeleteObjectTagging` |
| CopyObject | `PUT` with `x-amz-copy-source` | read on the source, `s3:PutObject` on the target |
| CreateMultipartUpload | `POST /B/K?uploads` | `s3:PutObject` |
| UploadPart, UploadPartCopy | `PUT /B/K?partNumber&uploadId` | `s3:PutObject` |
| CompleteMultipartUpload | `POST /B/K?uploadId` | `s3:PutObject` |
| AbortMultipartUpload | `DELETE /B/K?uploadId` | `s3:AbortMultipartUpload` |
| ListParts | `GET /B/K?uploadId` | `s3:ListMultipartUploadParts` |

## Headers

- **Reading:** `Range` (one range), `If-Match`, `If-None-Match`,
  `If-Modified-Since`, `If-Unmodified-Since`, and the `response-*` parameters.
- **Writing:** `If-None-Match: *` and `If-Match` for conditional writes.
- **Kept for a time:** `x-noglobe-expires-in: <seconds>` on PutObject, CreateMultipartUpload and
  CopyObject, from 60 to 315360000. Answers carry `x-noglobe-expires-at` (Unix seconds) and
  `x-amz-expiration`. [How files end](Buckets-and-objects.md#files-that-end-by-themselves).
- **Stored with the object:** `Content-Type`, `Cache-Control`,
  `Content-Disposition`, `Content-Encoding`, `Content-Language`, `Expires`,
  `x-amz-meta-*` (2 KiB in total).
- **Tags:** `x-amz-tagging` for uploads, `x-amz-tagging-directive` for copies,
  `x-amz-tagging-count` in answers.
- **Web pages:** `Origin` and preflight requests, for buckets with CORS rules.
- **Protection:** `x-amz-server-side-encryption: AES256`,
  `x-amz-server-side-encryption-customer-*` and the same for the source of a copy (SSE-C),
  `x-amz-object-lock-mode`, `-retain-until-date` and `-legal-hold`,
  `x-amz-bypass-governance-retention`.
- **Integrity:** `Content-MD5` and `x-amz-checksum-*`, checked before the object
  becomes visible.
- `x-amz-acl: private` and `x-amz-storage-class: STANDARD` are accepted because
  they describe what happens anyway. Other values are refused.
- Objects are served with `Content-Security-Policy: sandbox` and
  `X-Content-Type-Options: nosniff`, so an uploaded web page cannot attack the
  console on the same address.

## S3 clients

Any client that uses the operations above works. The one thing to set is
**path-style addressing** (`https://host/bucket/key`). Virtual-hosted-style
(`https://bucket.host/key`) needs [a setting on the server](Configuration.md#a-host-for-each-bucket),
wildcard DNS and a wildcard certificate. Sign with SigV4 and an access key.

AWS CLI:

```sh
aws configure set aws_access_key_id    AKIA...
aws configure set aws_secret_access_key ...
aws --endpoint-url https://storage.example.com s3 ls
aws --endpoint-url https://storage.example.com s3 cp file.bin s3://my-bucket/
```

rclone (`~/.config/rclone/rclone.conf`):

```ini
[noglobe]
type = s3
provider = Other
access_key_id = AKIA...
secret_access_key = ...
endpoint = https://storage.example.com
force_path_style = true
```

These operations are exercised with real SigV4 signatures by the server's
integration tests on every change; a full third-party conformance run is planned.

## Public access block

`PublicAccessBlock` and `GetBucketPolicyStatus` are mapped to noglobe's model. A noglobe
bucket policy never grants anonymous access — it is for signed-in users, and anonymous
access is the separate [public-sharing](Buckets-and-objects.md) feature — so the two ACL
flags are stored for compatibility but have no effect. `BlockPublicPolicy` or
`RestrictPublicBuckets` stop a bucket's objects from being shared publicly, and turn
anonymous visitors away from objects that already are. `IsPublic` reports whether anything
in the bucket is shared publicly.

## Browser uploads (POST)

A web application can let a visitor's browser upload a file **directly** to a bucket, without
the file passing through the application and without giving the browser a secret key. The
application signs a **POST policy** — a Base64 JSON document with an expiry and conditions —
and the browser submits it in a multipart form, with the file as the last field.

| Operation | Request | Permission |
|---|---|---|
| PostObject | `POST /B` (multipart/form-data) | the key's owner needs `s3:PutObject` |

The form fields, before the `file` field:

| Field | Meaning |
|---|---|
| `key` | The object key. `${filename}` is replaced by the uploaded file's name |
| `policy` | Base64 of the policy JSON |
| `x-amz-credential` | `ACCESS_KEY/YYYYMMDD/REGION/s3/aws4_request` |
| `x-amz-signature` | hex HMAC-SHA256 of the Base64 policy with the signing key |
| `Content-Type`, `x-amz-meta-*`, cache headers | Stored with the object |
| `success_action_status` (`200`/`201`/`204`) or `success_action_redirect` | What the browser gets back |

Conditions understood in the policy: an exact `{"field":"value"}`, `["eq", "$field", "value"]`,
`["starts-with", "$field", "prefix"]`, and `["content-length-range", min, max]`. Always set a
`content-length-range`, and a `starts-with` on `$key`, so an upload cannot grow without bound or
land anywhere in the bucket.

A POST upload to a plain bucket is streamed, so it may be any size the `content-length-range`
allows. A bucket with default encryption buffers the upload, so there it is capped at 64 MiB
(larger encrypted files use PutObject or multipart). Example form:

```html
<form action="https://storage.example.com/my-bucket" method="post" enctype="multipart/form-data">
  <input type="hidden" name="key" value="uploads/customer-42/${filename}">
  <input type="hidden" name="x-amz-credential" value="AKIA.../20260101/us-east-1/s3/aws4_request">
  <input type="hidden" name="policy" value="eyJleHBpcm...">
  <input type="hidden" name="x-amz-signature" value="a1b2...">
  <input type="hidden" name="success_action_status" value="201">
  <input type="file" name="file">
  <button>Upload</button>
</form>
```

## Not implemented

Lifecycle transitions, ACLs, encryption with a KMS key for each bucket (SSE-KMS), MFA
delete, notifications to topics and functions, replication metrics, inventory, static websites, `SelectObjectContent`, and reading a single part with `partNumber`.

## Errors

Errors have the S3 XML format and status codes:

```xml
<?xml version="1.0" encoding="UTF-8"?>
<Error><Code>NoSuchKey</Code><Message>The specified key does not exist.</Message>
<Resource>/photos/cat.jpg</Resource><RequestId>019b...</RequestId></Error>
```

`503 SlowDown` and `503 ServiceUnavailable` mean "try again shortly"; SDKs do so
by themselves. A caller who may not list a bucket gets `AccessDenied` instead of
`NoSuchKey`, so keys cannot be guessed.
