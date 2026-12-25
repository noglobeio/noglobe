# Quick start

This starts one server on your own computer. It listens on localhost only.

## 1. Get the programs

Build them from source (Rust 1.89 or newer, Node.js 24 or newer):

```sh
npm --prefix crates/noglobe-console/web ci
npm --prefix crates/noglobe-console/web run build
cargo build --release
export PATH="$PWD/target/release:$PATH"
```

This gives you `noglobed` (the server) and `noglobe` (the administration tool).

## 2. Prepare a disk

noglobe never formats a disk on its own. Formatting needs an empty directory
and the same path twice, so a typing mistake cannot destroy anything.

```sh
mkdir -p ~/noglobe/disk1
noglobe disk format ~/noglobe/disk1 --confirm ~/noglobe/disk1
```

## 3. Write the configuration

`~/noglobe/noglobe.toml`:

```toml
[s3]
listen = "127.0.0.1:9000"
region = "us-east-1"

[[disk]]
path = "/home/me/noglobe/disk1"

[security]
master_key_file = "/home/me/noglobe/master.key"
```

## 4. Create the first user

There is no default password. The server must not be running yet.

```sh
noglobe admin bootstrap --config ~/noglobe/noglobe.toml --generate-password
```

The password is shown once. The command also creates the master key. **Back up
the master key** somewhere else: without it, access keys and two-factor secrets
cannot be read any more.

## 5. Start

```sh
noglobed --config ~/noglobe/noglobe.toml
```

Open <http://localhost:9000>, sign in as `root`, and set up two-factor
authentication when asked.

## 6. Store something

Create an access key under **My access keys**, then:

```sh
export AWS_ACCESS_KEY_ID=NK... AWS_SECRET_ACCESS_KEY=... AWS_DEFAULT_REGION=us-east-1
aws --endpoint-url http://localhost:9000 s3 mb s3://photos
aws --endpoint-url http://localhost:9000 s3 cp cat.jpg s3://photos/
aws --endpoint-url http://localhost:9000 s3 ls s3://photos
```

For applications, create a separate user with a policy instead of using root:
see [Users and policies](Users-and-policies.md).
