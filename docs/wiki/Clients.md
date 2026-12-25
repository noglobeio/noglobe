# Clients and SDKs

noglobe speaks the S3 API, so existing S3 tools work. They need four things:

| Setting | Value |
|---|---|
| Endpoint | the server's address, e.g. `https://storage.example.com` |
| Region | as in the configuration, `us-east-1` by default |
| Access key and secret key | from **My access keys** in the console |
| Addressing | **path style** (`https://host/bucket/key`) |

Path style must be switched on in most SDKs. Signature version 4 is required.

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

## What has been tested

The project's own test run uses AWS CLI and boto3 against a real server:
buckets, small and multipart uploads, ranges, copies, listings, batch deletes,
presigned addresses and awkward key names. The JavaScript, Go, Rust and rclone
settings above follow those tools' documentation and have not been run by us
yet.
