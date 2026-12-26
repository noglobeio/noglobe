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
| One object | 48.8 TiB |
| Single upload (one `PUT`) | 5 GiB |
| Multipart upload | 10,000 parts of 5 MiB to 5 GiB (the last may be smaller) |
| Upload in the console | 48.8 TiB, in parts by itself |
| User metadata | 2 KiB per object |
| Batch delete | 1,000 keys per request |

S3 tools switch to multipart uploads by themselves. Many use parts of 8 MiB, which
end at 80 GB with 10,000 parts. For larger files set the size of the parts, at least
the size of the file divided by 10,000. For terabytes, 256 MiB is a good choice:

```sh
aws configure set default.s3.multipart_chunksize 256MB
rclone copy backup.tar noglobe:backups --s3-chunk-size 256M --s3-upload-concurrency 8
mc cp backup.tar noglobe/backups      # chooses the size itself
```

An upload in parts survives a broken connection: only the part is sent again. What an
aborted upload leaves behind can be deleted under **Unfinished uploads** in the console, or by a
[lifecycle rule](#lifecycle-rules).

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

Without versioning, a deleted object is gone for users at once. The space of large objects is freed after 24 hours, or sooner with
[`keep_deleted_hours`](Configuration.md#storage); until then the chunk
files still exist on disk, which can help in an emergency but is not a backup.

## Files that end by themselves

An upload can say how long the file is needed. After that time nobody can read it, and the
server deletes it within seconds. No rule and no clean-up job is needed.

- **In the console:** choose **Keep for** when you upload. Lists show when a file ends.
- **In an application:** `expiresIn` in the [libraries](Clients.md).
- **With any S3 tool:** the header `x-noglobe-expires-in` with the number of seconds, from 60
  up to 315360000 (3650 days).

```sh
curl --aws-sigv4 "aws:amz:us-east-1:s3" --user "$KEY:$SECRET" -T report.pdf \
  -H "x-amz-content-sha256: UNSIGNED-PAYLOAD" -H "x-noglobe-expires-in: 2592000" \
  https://storage.example.com/documents/report.pdf
```

| | |
|---|---|
| Uploading again under the same name | the new file has its own time, or none |
| Copying or restoring a file | the copy stays, unless you give it a time |
| Versioning | only this version is deleted; older ones stay in the list, and the name shows nothing |
| Object lock | the file is hidden, and deleted when its lock ends |
| Replication | the other side gets the same end |
| Changing the time | upload the file again, or copy it onto itself with the header |

The space of large files is freed like after any [deletion](#deleting). For "delete
everything under `logs/` after 30 days", a [lifecycle rule](#lifecycle-rules) is simpler.

## Versioning

Turn it on in the **Settings** of a bucket, when you create it, or with

```sh
aws --profile noglobe s3api put-bucket-versioning --bucket documents \
  --versioning-configuration Status=Enabled
```

From then on an overwritten object stays as an older version, and a deleted one is
only hidden behind a delete marker. In the console, the panel of an object shows
its versions, and **Deleted objects** brings back what was deleted.

- Every version takes up its full space. A lifecycle rule can remove old ones.
- Deleting a single version is final.
- Versioning can be suspended, not removed: existing versions stay.
- A bucket can only be deleted when all versions are gone.

Versioning is no backup: it does not help against a lost cluster.

## Object lock

A locked version cannot be deleted or replaced until its time is over (write once,
read many). Turn it on for a bucket, with a default time for new objects if you
like. This cannot be undone, and versioning stays on.

| | |
|---|---|
| Governance | users with `s3:BypassGovernanceRetention` can delete or shorten |
| Compliance | **nobody** can delete or shorten before the time is over, not even root |
| Legal hold | no end date; stays until somebody with `s3:PutObjectLegalHold` removes it |

Try it with governance and a short time first. A mistake in compliance mode costs
the space until the date has passed.

## Lifecycle rules

Rules delete by themselves, once a day after midnight UTC:

- objects some days after they were written, or from a date on
- old versions some days after they were replaced, keeping the newest few
- delete markers with nothing behind them
- unfinished multipart uploads

A rule applies to a prefix, and if you want to objects of a certain size or with
certain tags. In the
console they are on the **Lifecycle** tab. A new rule starts within a minute, for
everything that is old enough already.

## Encryption

With encryption on, new objects are encrypted on disk with AES-256-GCM and a key
of their own. Turn it on for a bucket, for a single upload with
`x-amz-server-side-encryption: AES256`, or for everything with
[`encrypt = true`](Configuration.md#storage). Existing objects stay as they are;
copy an object onto itself to encrypt it.

> The keys are sealed with the master key. **If the master key is lost, encrypted
> objects are lost.** [Back it up](Backup-and-recovery.md) first.

Names, sizes, dates and metadata of objects are not encrypted.

### With a key of your own (SSE-C)

The server can also encrypt with a key that you send with each upload and download
and that it never stores. Without this key nobody can read the object, not even
with the master key. **If you lose it, the object is lost.**

```sh
openssl rand 32 > my.key
aws --profile noglobe s3 cp secret.pdf s3://documents/ --sse-c AES256 --sse-c-key fileb://my.key
aws --profile noglobe s3 cp s3://documents/secret.pdf . --sse-c AES256 --sse-c-key fileb://my.key
```

Such requests need HTTPS configured in noglobe itself; a proxy that ends TLS in
front of it is not enough. The console cannot show these objects, and they are not
replicated to other sites.

## Tags

Objects can have up to 10 tags, buckets up to 50: short names with a value, for
example `project=apollo`. In the console they are in the panel of an object and on the
**Settings** tab of a bucket; S3 tools use `put-object-tagging` or the header
`x-amz-tagging`. Unlike metadata, tags can be changed without writing the object
again. [Lifecycle rules](#lifecycle-rules) and
[policies](Users-and-policies.md#conditions) can refer to them.

## Access from web pages (CORS)

A browser lets the script of one web site use another server only if that server
agrees. If a web application uploads to a bucket or loads objects with a script, add
a rule on the **Settings** tab, or with `put-bucket-cors`: the origin of the pages
(`https://app.example.com`), and what they may do.

This gives nobody access. Requests still need a signature, usually a
[presigned address](Clients.md) from your own server, unless the object is
[public](#public-files).

## Previews

The console shows images, PDF, audio, video and text files directly. Files are
shown in a locked-down frame: scripts inside an uploaded file cannot run and
cannot reach the console.

## Sharing

Everything is private until you share it. There are three ways to give a file to
people without an account; all of them only read.

| | Ends | Made in | Good for |
|---|---|---|---|
| **Link** | after a time you choose, up to 366 days, or when you end it | console | sending somebody a file |
| **Public** object, folder or bucket | when you make it private again | console | images and downloads of a web site |
| **Link of an application** | after a time it chooses, up to 366 days | [library](Clients.md) or any S3 tool | a mail for each customer |

### Links

Press **Share** on a file, choose how long the link works, and copy it. Whoever has it
can open that one file. The **Sharing** tab of the bucket lists all links; the bin ends
one at once.

A link is worth what its creator may read. It stops working when that user is disabled or
loses the permission. It always opens the current version of the file.

### Public files

In the same window, **Make public** opens a file to anyone who knows its address:

```text
https://storage.example.com/BUCKET/path/to/logo.svg
```

To open a folder, select it in the list and press **Make folder public**. The **Sharing**
tab does the same for the whole bucket, and shows everything that is public. Lists mark it
with **Public**, and the Security center names the buckets.

- Public belongs to the name. A file that is replaced, or added to a public folder, is
  public as well.
- Visitors cannot list a bucket, see old versions, or change anything.
- A `Deny` in the [bucket policy](Users-and-policies.md#bucket-policies) for `"*"` keeps
  parts of a public bucket closed. An `Allow` for `"*"` means every **signed-in** user and
  never makes anything public.
- Files encrypted with a [key of the client](Security.md) cannot be shared this way.
- For scripts of other web sites, add a [CORS rule](#access-from-web-pages-cors) too.
  Images and downloads work without one.

Who may do it: a link needs `s3:GetObject`, making one file public also `s3:PutObjectAcl`,
and a folder or bucket also `s3:PutBucketPolicy`.

Links contain the address you opened the console at. If applications use another one, set
[`public_url`](Configuration.md#s3) under `[s3]`. There, `sharing = false` switches all of
this off.

### Links made by applications

An application makes a link with its access key, without asking the server, so there may be
millions of them. S3 calls this a presigned address. The person who gets it needs no account
and no password and can open the file as often as they like until the link ends.

- Reading: up to 366 days. Uploading: up to 7 days.
- A link opens one file. Changing anything in it makes it invalid.
- It ends early when the file is deleted, or when the key that made it is disabled. Give each
  application its own key.
- **Whoever has the link can open the file.** Send it only to the person it is for, let it live
  as short as possible, and let the file [end by itself](#files-that-end-by-themselves) too.
- For very sensitive files, let people sign in to your application and make a link for a few
  minutes when they press Download.

```sh
aws --profile noglobe s3 presign s3://documents/report.pdf --expires-in 86400
```
