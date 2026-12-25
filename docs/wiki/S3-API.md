# S3 API

Address: the `[s3]` listener, path style only (`https://host/BUCKET/KEY`).
What is not listed here is answered with `501 NotImplemented`; noglobe never
accepts a setting and then ignores it.

## Signing

| | |
|---|---|
| Signature version 4, `Authorization` header | yes |
| Presigned addresses (up to 7 days) | yes |
| Signed and unsigned streaming (`aws-chunked`), with trailing checksums | yes |
| `UNSIGNED-PAYLOAD` | yes |
| Signature version 2, version 4A, POST policies | no |
| Anonymous requests | no |
| Temporary credentials (STS) | no |

## Service and buckets

| Operation | Request | Permission |
|---|---|---|
| ListBuckets | `GET /` | `s3:ListAllMyBuckets`; without it, only buckets the caller may list |
| CreateBucket | `PUT /B` | `s3:CreateBucket` |
| HeadBucket | `HEAD /B` | `s3:ListBucket` |
| DeleteBucket (must be empty) | `DELETE /B` | `s3:DeleteBucket` |
| GetBucketLocation | `GET /B?location` | `s3:GetBucketLocation` |
| GetBucketVersioning (always "off") | `GET /B?versioning` | `s3:GetBucketVersioning` |
| Get / Put / DeleteBucketPolicy | `?policy` | `s3:GetBucketPolicy`, `s3:PutBucketPolicy`, `s3:DeleteBucketPolicy` |
| ListObjectsV2, ListObjects | `GET /B?list-type=2`, `GET /B` | `s3:ListBucket` |
| ListMultipartUploads (no delimiter) | `GET /B?uploads` | `s3:ListBucketMultipartUploads` |
| DeleteObjects (up to 1000) | `POST /B?delete` | `s3:DeleteObject` for each key |

## Objects

| Operation | Request | Permission |
|---|---|---|
| PutObject | `PUT /B/K` | `s3:PutObject` |
| GetObject, HeadObject | `GET`, `HEAD /B/K` | `s3:GetObject` |
| DeleteObject | `DELETE /B/K` | `s3:DeleteObject` |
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
- **Stored with the object:** `Content-Type`, `Cache-Control`,
  `Content-Disposition`, `Content-Encoding`, `Content-Language`, `Expires`,
  `x-amz-meta-*` (2 KiB in total).
- **Integrity:** `Content-MD5` and `x-amz-checksum-*`, checked before the object
  becomes visible.
- `x-amz-acl: private` and `x-amz-storage-class: STANDARD` are accepted because
  they describe what happens anyway. Other values are refused.
- Objects are served with `Content-Security-Policy: sandbox` and
  `X-Content-Type-Options: nosniff`, so an uploaded web page cannot attack the
  console on the same address.

## Not implemented

Versioning, lifecycle rules, object lock, tagging, ACLs, CORS, server-side
encryption, replication between deployments, notifications, inventory, static
websites, `SelectObjectContent`, browser form uploads, virtual-hosted-style
addresses, and reading a single part with `partNumber`.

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
