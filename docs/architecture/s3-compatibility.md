# S3 Compatibility Matrix

Legend: ✅ implemented · 🟡 partial · 📅 planned (milestone) · ❌ not planned.
**As of milestone 2, no S3 operation is implemented**; the listener returns a
standard `NotImplemented` error (HTTP 501, `application/xml`,
`x-amz-request-id`) for every request, including HEAD (no body).

## Protocol

| Feature | Status | Notes |
|---|---|---|
| Path-style addressing | 📅 M5 | |
| Virtual-hosted-style | 📅 M5 | requires `s3.domain` config |
| SigV4 header auth | 📅 M4 | |
| SigV4 presigned URLs | 📅 M4 | |
| SigV4 streaming (aws-chunked) | 📅 M4 | incl. trailing checksums |
| SigV2 | ❌ | deprecated by AWS |
| HTTP/2 | 🟡 | cleartext h2c (prior knowledge) enabled; TLS/ALPN arrives with M4; untested with SDKs |
| Error XML format | 🟡 | format implemented for NotImplemented |
| `Expect: 100-continue` | 📅 M5 | |

## Bucket operations

| Operation | Status |
|---|---|
| CreateBucket / DeleteBucket / HeadBucket / ListBuckets | 📅 M5 |
| GetBucketLocation | 📅 M5 |
| Get/PutBucketVersioning | 📅 M9 |
| Get/Put/DeleteBucketLifecycleConfiguration | 📅 M9 |
| Get/Put/DeleteBucketPolicy | 📅 M5 (policy engine M4) |
| Get/Put/DeleteBucketEncryption | 📅 M10 |
| Get/Put/DeleteBucketCors | 📅 M9 |
| Get/PutBucketTagging | 📅 M9 |
| Object Lock configuration | 📅 later |
| Bucket notifications, replication, website, logging, ACLs (beyond canned private) | ❌ for MVP |

## Object operations

| Operation | Status | Notes |
|---|---|---|
| PutObject | 📅 M5 | streaming, Content-MD5, x-amz-checksum-* |
| GetObject | 📅 M5 | Range (single range), conditional headers |
| HeadObject | 📅 M5 | |
| DeleteObject / DeleteObjects | 📅 M5 | |
| CopyObject | 📅 M5 | metadata directive |
| ListObjectsV2 | 📅 M5 | prefix, delimiter, continuation, start-after |
| ListObjects (v1) | 📅 M5 | |
| ListObjectVersions | 📅 M9 | |
| CreateMultipartUpload / UploadPart / Complete / Abort / ListParts / ListMultipartUploads | 📅 M5 | 5 MiB min part (except last), 10 000 parts, 5 TiB object |
| UploadPartCopy | 📅 M9 | |
| Conditional writes (If-None-Match `*`, If-Match) | 📅 M5 | |
| Get/PutObjectTagging | 📅 M9 | |
| Multi-range GET | ❌ | S3 does not support it either |
| SelectObjectContent, RestoreObject, torrent | ❌ | |

## Limits and deviations

| Item | Noglobe | S3 |
|---|---|---|
| Object key | 1–1024 bytes UTF-8, **no U+0000** | 1–1024 bytes UTF-8 |
| Bucket names | S3 general-purpose rules, dots allowed | same |
| Max object size | 5 TiB (planned) | 5 TiB |
| Max single PUT | 5 GiB (planned) | 5 GiB |
| User metadata | 2 KiB (planned) | 2 KiB |
| Consistency | strong | strong |

Compatibility testing plan: run the Ceph `s3-tests` suite and smoke tests
with aws-cli, boto3, the AWS Rust SDK, rclone, and MinIO `mc`; track pass
rates per milestone in this file.
