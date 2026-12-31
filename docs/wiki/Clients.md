# Clients and SDKs

There are two ways to use noglobe from a program:

- **The noglobe libraries**, for nine languages. They store files, end them by themselves, make
  links for people, and administer the storage.
- **Any S3 tool or SDK**, such as the AWS CLI. See [Any S3 client](#any-s3-client).

Both use an access key. A program never signs in with a password.

## Libraries

| Language | Install | Source and examples | Needs |
|---|---|---|---|
| Java, Kotlin | [`io.noglobe:noglobe-client`](https://central.sonatype.com/artifact/io.noglobe/noglobe-client) | [noglobe-java](https://github.com/noglobeio/noglobe-java) | Java 17 |
| JavaScript, TypeScript | `npm install @noglobe/client` | [noglobe-js](https://github.com/noglobeio/noglobe-js) | Node 20 |
| Python | `pip install noglobe` | [noglobe-python](https://github.com/noglobeio/noglobe-python) | Python 3.9 |
| C# | `dotnet add package Noglobe.Client` | [noglobe-csharp](https://github.com/noglobeio/noglobe-csharp) | .NET 8 |
| Go | `go get github.com/noglobeio/noglobe-go` | [noglobe-go](https://github.com/noglobeio/noglobe-go) | Go 1.23 |
| PHP | `composer require noglobe/client` | [noglobe-php](https://github.com/noglobeio/noglobe-php) | PHP 8.1 |
| Ruby | `gem install noglobe` | [noglobe-ruby](https://github.com/noglobeio/noglobe-ruby) | Ruby 2.6 |
| Rust | `cargo add noglobe-client` | [noglobe-rust](https://github.com/noglobeio/noglobe-rust) | Rust 1.85 |
| Swift | the address of the repository, in Xcode or `Package.swift` | [noglobe-swift](https://github.com/noglobeio/noglobe-swift) | macOS 12, iOS 15 |

Each has two classes, with the same names in every language apart from its customs:

| Class | For |
|---|---|
| `NoglobeClient` | files: upload, download, list, delete, links |
| `NoglobeAdmin` | buckets, users, policies, keys and settings |

In Go, Rust, PHP and Ruby they are called `Client` and `Admin`. The libraries of version 0.4 signed
in with a user name and a password; from 0.5 on they use access keys, and need a server of
version 0.5 or newer.

## Send a file to a customer

An application makes a PDF, stores it and mails the customer a link. The customer opens it
without an account. The file is deleted after 90 days, the link ends after 30.

1. In the console open **Buckets**, make a private bucket `statements` and choose **Connect an
   application**. This makes an access key that can only use this bucket, and shows the program below
   with your address filled in.
2. Give the application the two parts of the key as `NOGLOBE_ACCESS_KEY` and `NOGLOBE_SECRET_KEY`.
3. Upload the file and make the link:

**Java**

```java
NoglobeClient storage = NoglobeClient.builder()
    .endpoint("https://files.example.com")
    .accessKey(System.getenv("NOGLOBE_ACCESS_KEY"))
    .secretKey(System.getenv("NOGLOBE_SECRET_KEY"))
    .build();

storage.upload("statements", "2026/12/customer-1842.pdf", pdf,
    new UploadOptions().expiresIn(Duration.ofDays(90)));

String link = storage.createLink("statements", "2026/12/customer-1842.pdf",
    Duration.ofDays(30), "Statement December 2026.pdf");
```

**JavaScript**

```js
const storage = new NoglobeClient({
  endpoint: "https://files.example.com",
  accessKey: process.env.NOGLOBE_ACCESS_KEY,
  secretKey: process.env.NOGLOBE_SECRET_KEY,
});

await storage.upload("statements", "2026/12/customer-1842.pdf", pdf, { expiresIn: 90 * 86_400 });

const link = await storage.createLink("statements", "2026/12/customer-1842.pdf", 30 * 86_400, {
  downloadAs: "Statement December 2026.pdf",
});
```

**Python**

```python
storage = NoglobeClient(
    endpoint="https://files.example.com",
    access_key=os.environ["NOGLOBE_ACCESS_KEY"],
    secret_key=os.environ["NOGLOBE_SECRET_KEY"],
)

storage.upload("statements", "2026/12/customer-1842.pdf", pdf, expires_in=timedelta(days=90))

link = storage.create_link("statements", "2026/12/customer-1842.pdf", timedelta(days=30),
                           download_as="Statement December 2026.pdf")
```

The other languages look the same; their repositories have the whole example.

What to know about it:

- **Nothing is public.** The bucket stays private, and the link opens this one file.
- **The link is the key to the file.** Whoever has it can open it, also when the mail is forwarded.
  Send it only to the customer, and keep the time short. For very sensitive files, let the customer
  sign in to your application, and make a link for a few minutes there.
- **To end a link early**, delete the file, or disable the access key: that ends all links made with it.
- **Making a link asks nobody.** The library calculates it, so it also "works" for a file that does not
  exist; the customer would then see a page that says so.
- **The address in the link** is the `endpoint`. If the application reaches the storage under another
  address than the customers, set `publicEndpoint` too.

More: [files that end](Buckets-and-objects.md#files-that-end-by-themselves),
[links made by applications](Buckets-and-objects.md#links-made-by-applications), [the API behind it](S3-API.md).

## Administration

`NoglobeAdmin` calls the [management API](Console-API.md): buckets, users, groups, policies,
access keys and settings. Its key needs a policy of its own that names the `iam:` or `admin:` actions, see
[Users and policies](Users-and-policies.md). Give it only to the program that administers, never
to the one that stores files.

```js
const admin = new NoglobeAdmin({ endpoint, accessKey, secretKey });
await admin.createBucket({ name: "statements" });
```

## Any S3 client

noglobe speaks the S3 API, so existing S3 tools work. They need four things:

| Setting | Value |
|---|---|
| Endpoint | the server's address, e.g. `https://storage.example.com` |
| Region | as in the configuration, `us-east-1` by default |
| Access key and secret key | from **My access keys** in the console |
| Addressing | **path style** (`https://host/bucket/key`) |

Path style must be switched on in most SDKs, unless the server gives
[each bucket a host](Configuration.md#a-host-for-each-bucket). Signature version 4 is required.

Presigned addresses hold the host in their signature. Make them with the address that the
visitor will use, and let a proxy in front pass the `Host` header on unchanged.

### AWS CLI

```ini
# ~/.aws/config
[profile noglobe]
region = us-east-1
endpoint_url = https://storage.example.com
s3 =
  addressing_style = path
```

```sh
aws configure set aws_access_key_id NK... --profile noglobe
aws configure set aws_secret_access_key ... --profile noglobe
aws --profile noglobe s3 cp backup.tar s3://backups/
aws --profile noglobe s3 sync ./site s3://site --delete
aws --profile noglobe s3 presign s3://backups/backup.tar --expires-in 3600
```

### Python (boto3)

```python
import boto3
from botocore.config import Config

s3 = boto3.client(
    "s3",
    endpoint_url="https://storage.example.com",
    region_name="us-east-1",
    aws_access_key_id="NK...",
    aws_secret_access_key="...",
    config=Config(signature_version="s3v4", s3={"addressing_style": "path"}),
)
s3.upload_file("report.pdf", "documents", "2026/report.pdf")
url = s3.generate_presigned_url(
    "get_object", Params={"Bucket": "documents", "Key": "2026/report.pdf"}, ExpiresIn=3600
)
```

`signature_version="s3v4"` matters for presigned addresses: boto3 otherwise
makes the outdated version 2 for custom endpoints, which noglobe refuses.

### JavaScript / TypeScript

```ts
import { S3Client, PutObjectCommand } from "@aws-sdk/client-s3";

const s3 = new S3Client({
  endpoint: "https://storage.example.com",
  region: "us-east-1",
  forcePathStyle: true,
  credentials: { accessKeyId: "NK...", secretAccessKey: "..." },
});
await s3.send(new PutObjectCommand({ Bucket: "documents", Key: "hello.txt", Body: "hello" }));
```

### PHP and Laravel

```php
$s3 = new Aws\S3\S3Client([
    'region' => 'us-east-1',
    'endpoint' => 'https://storage.example.com',
    'use_path_style_endpoint' => true,
    'credentials' => ['key' => 'NK...', 'secret' => '...'],
]);
$s3->putObject(['Bucket' => 'documents', 'Key' => 'hello.txt', 'Body' => 'hello']);
```

In Laravel, the `s3` disk needs these lines in `.env`:

```ini
AWS_ACCESS_KEY_ID=NK...
AWS_SECRET_ACCESS_KEY=...
AWS_DEFAULT_REGION=us-east-1
AWS_BUCKET=documents
AWS_ENDPOINT=https://storage.example.com
AWS_USE_PATH_STYLE_ENDPOINT=true
```

`temporaryUrl()` and `temporaryUploadUrl()` work. Two things to know:

- **`AWS_ENDPOINT` has to be the address that visitors use**, not an internal one such as
  `http://noglobe:9000`. The host is part of the signature, so an address whose host is changed
  afterwards ends in `SignatureDoesNotMatch`. The option `temporary_url` of the disk does exactly
  that change, so leave it out.
- **Leave out the visibility `public`.** It uses ACLs, which noglobe does not have. Make a folder
  or a bucket public in the console instead, under **Sharing**.

### Go

```go
cfg, _ := config.LoadDefaultConfig(ctx,
    config.WithRegion("us-east-1"),
    config.WithCredentialsProvider(credentials.NewStaticCredentialsProvider("NK...", "...", "")))
client := s3.NewFromConfig(cfg, func(o *s3.Options) {
    o.BaseEndpoint = aws.String("https://storage.example.com")
    o.UsePathStyle = true
})
```

### Rust

```rust
let conf = aws_sdk_s3::Config::builder()
    .behavior_version_latest()
    .endpoint_url("https://storage.example.com")
    .region(aws_sdk_s3::config::Region::new("us-east-1"))
    .credentials_provider(aws_sdk_s3::config::Credentials::new("NK...", "...", None, None, "static"))
    .force_path_style(true)
    .build();
let s3 = aws_sdk_s3::Client::from_conf(conf);
```

### rclone

```ini
[noglobe]
type = s3
provider = Other
endpoint = https://storage.example.com
region = us-east-1
access_key_id = NK...
secret_access_key = ...
force_path_style = true
```

Copy everything from another S3 server, which is a second section in the same file, and
compare afterwards:

```sh
rclone sync old:photos noglobe:photos --progress
rclone check old:photos noglobe:photos
```

### restic

Encrypted backups into the bucket `backup`. In the console, make the bucket, and an access key with
this policy, so that whoever finds the key reaches nothing else:

```json
{
  "Version": "2012-10-17",
  "Statement": [
    {
      "Effect": "Allow",
      "Action": ["s3:ListBucket", "s3:GetBucketLocation"],
      "Resource": "arn:noglobe:s3:::backup"
    },
    {
      "Effect": "Allow",
      "Action": ["s3:GetObject", "s3:PutObject", "s3:DeleteObject"],
      "Resource": "arn:noglobe:s3:::backup/*"
    }
  ]
}
```

```sh
export AWS_ACCESS_KEY_ID=NK...
export AWS_SECRET_ACCESS_KEY=...
export AWS_DEFAULT_REGION=us-east-1
export RESTIC_REPOSITORY=s3:https://storage.example.com/backup/laptop
export RESTIC_PASSWORD_FILE=~/.restic-password     # without it the backup cannot be read

restic init                                        # once
restic backup ~/Documents
restic snapshots
restic check
restic restore latest --target /tmp/restored
restic forget --keep-daily 7 --keep-weekly 4 --prune
```

Try a restore before you need one, and keep the password somewhere else than on this computer.

### Terraform

The [AWS provider](https://registry.terraform.io/providers/hashicorp/aws/latest) manages buckets
on noglobe with these settings. The access key comes from the environment, so it does not end up in
a file:

```hcl
terraform {
  required_providers {
    aws = {
      source  = "hashicorp/aws"
      version = "~> 6.0"
    }
  }
}

provider "aws" {
  region = "us-east-1"
  endpoints {
    s3 = "https://storage.example.com"
  }
  s3_use_path_style           = true
  skip_credentials_validation = true # there is no STS
  skip_metadata_api_check     = true
  skip_requesting_account_id  = true # and no IAM of AWS
}

resource "aws_s3_bucket" "photos" {
  bucket = "photos"
}

resource "aws_s3_bucket_versioning" "photos" {
  bucket = aws_s3_bucket.photos.id
  versioning_configuration {
    status = "Enabled"
  }
}
```

```sh
export AWS_ACCESS_KEY_ID=NK...
export AWS_SECRET_ACCESS_KEY=...
terraform init
terraform apply
```

| Works | Refused with `NotImplemented` |
|---|---|
| `aws_s3_bucket`, also with tags (from noglobe 0.10.1) and object lock | `aws_s3_bucket_acl`, `aws_s3_bucket_ownership_controls` |
| `aws_s3_bucket_versioning` | `aws_s3_bucket_logging` |
| `aws_s3_bucket_lifecycle_configuration`; the provider itself waits about a minute | `aws_s3_bucket_website_configuration` |
| `aws_s3_bucket_policy`, `aws_s3_bucket_public_access_block` | `aws_s3_bucket_accelerate_configuration` |
| `aws_s3_bucket_cors_configuration` | `aws_s3_bucket_request_payment_configuration` |
| `aws_s3_bucket_server_side_encryption_configuration` with `AES256` | |
| `aws_s3_bucket_object_lock_configuration`, `aws_s3_object` | |

Users, access keys and policies of noglobe are not those of AWS: `aws_iam_*` does not reach them.
Access to a bucket is given with a policy instead of an ACL.

## What has been tested

The AWS CLI, boto3, the AWS SDKs for JavaScript and Go, and rclone were run with the
settings above against a real server: buckets, small and multipart uploads, ranges,
copies, listings, batch deletes and awkward key names, and where the tool has them
presigned addresses and conditional writes. The settings for Rust follow the
documentation of its SDK and have not been run by us yet. All commands for restic were
run with restic 0.18.0 and this policy, a restore included. The table for Terraform is the result
of version 1.17.3 with version 6 of the AWS provider: `apply`, a second `apply` without changes, and
`destroy`.
