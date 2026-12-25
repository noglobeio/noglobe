# Buckets and objects

## Names

Bucket names follow the S3 rules: 3 to 63 characters, lower-case letters,
digits, dots and hyphens, starting and ending with a letter or digit.

Object keys may be any UTF-8 text from 1 to 1024 bytes, including spaces,
emoji and every script. `/` in a key is shown as a folder in the console.
Keys are compared byte by byte. The console stores names of uploaded files in
the composed form (Unicode NFC), so that the same name typed on different
systems is the same key.

## Sizes

| | Limit |
|---|---|
| Single upload | 5 GiB |
| Multipart upload | 10,000 parts of 5 MiB to 5 GiB (the last may be smaller) |
| User metadata | 2 KiB per object |
| Batch delete | 1,000 keys per request |

S3 tools switch to multipart uploads by themselves.

## Guarantees

- A finished upload is on stable storage before the client gets its answer.
- Every read sees the latest finished write, also in listings, and also on
  other nodes of a cluster.
- A failed or interrupted upload is never visible. An existing object stays as
  it was until the new one is complete.
- Data is checked against its checksum each time it is read. In a cluster or
  with two disks, a damaged copy is skipped and another one is used.

## Avoiding overwrites

`If-None-Match: *` creates an object only if the key is free. `If-Match: "etag"`
replaces it only if nobody changed it in between. Exactly one of several
simultaneous requests wins; the others get `412 PreconditionFailed`.

## Deleting

There is no trash and no versioning yet: a deleted object is gone for users at
once. The space of large objects is freed after 24 hours, or sooner with
[`keep_deleted_hours`](Configuration.md#storage); until then the chunk
files still exist on disk, which can help in an emergency but is not a backup.

## Previews

The console shows images, PDF, audio, video and text files directly. Files are
shown in a locked-down frame: scripts inside an uploaded file cannot run and
cannot reach the console.

## Sharing

Create a presigned address: it allows one operation on one key for a limited
time, up to seven days, without an account.

```sh
aws --profile noglobe s3 presign s3://documents/report.pdf --expires-in 86400
```

Anonymous access is not supported. A bucket policy with `"Principal": "*"`
means every **signed-in** user, never the public.
