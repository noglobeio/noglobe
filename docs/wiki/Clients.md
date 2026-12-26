# Clients and SDKs

noglobe speaks the S3 API, so existing S3 tools work. They need four things:

| Setting | Value |
|---|---|
| Endpoint | the server's address, e.g. `https://storage.example.com` |
| Region | as in the configuration, `us-east-1` by default |
| Access key and secret key | from **My access keys** in the console |
| Addressing | **path style** (`https://host/bucket/key`) |

Path style must be switched on in most SDKs. Signature version 4 is required.

## Libraries for administration

Users, policies, keys and bucket settings are not part of S3. For these there are
libraries for the [console API](Console-API.md), each in a repository of its own:

| Language | Install | Source and examples | Needs |
|---|---|---|---|
| JavaScript, TypeScript | `npm install @noglobe/client` | [noglobe-js](https://github.com/noglobeio/noglobe-js) | Node 20 |
| Python | `pip install noglobe` | [noglobe-python](https://github.com/noglobeio/noglobe-python) | Python 3.9 |
| Go | `go get github.com/noglobeio/noglobe-go` | [noglobe-go](https://github.com/noglobeio/noglobe-go) | Go 1.22 |
| Rust | `cargo add noglobe-client` | [noglobe-rust](https://github.com/noglobeio/noglobe-rust) | Rust 1.85 |
| Java, Kotlin | [`io.noglobe:noglobe-client`](https://central.sonatype.com/artifact/io.noglobe/noglobe-client) | [noglobe-java](https://github.com/noglobeio/noglobe-java) | Java 17 |
| C# | `dotnet add package Noglobe.Client` | [noglobe-csharp](https://github.com/noglobeio/noglobe-csharp) | .NET 8 |
| PHP | `composer require noglobe/client` | [noglobe-php](https://github.com/noglobeio/noglobe-php) | PHP 8.1 |
| Ruby | `gem install noglobe` | [noglobe-ruby](https://github.com/noglobeio/noglobe-ruby) | Ruby 2.6 |
| Swift | the address of the repository, in Xcode or `Package.swift` | [noglobe-swift](https://github.com/noglobeio/noglobe-swift) | macOS 12, iOS 15 |

They sign in, with a second factor too, manage everything the console can, and
make links to files, and return the settings for an S3 SDK. All are tested against a real server.

## AWS CLI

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

## Python (boto3)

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

## JavaScript / TypeScript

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

## Go

```go
cfg, _ := config.LoadDefaultConfig(ctx,
    config.WithRegion("us-east-1"),
    config.WithCredentialsProvider(credentials.NewStaticCredentialsProvider("NK...", "...", "")))
client := s3.NewFromConfig(cfg, func(o *s3.Options) {
    o.BaseEndpoint = aws.String("https://storage.example.com")
    o.UsePathStyle = true
})
```

## Rust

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

## rclone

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

## What has been tested

The AWS CLI, boto3, the AWS SDKs for JavaScript and Go, and rclone were run with the
settings above against a real server: buckets, small and multipart uploads, ranges,
copies, listings, batch deletes and awkward key names, and where the tool has them
presigned addresses and conditional writes. The settings for Rust follow the
documentation of its SDK and have not been run by us yet.
