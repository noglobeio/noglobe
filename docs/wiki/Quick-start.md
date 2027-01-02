# Quick start

One server on your own computer, in about two minutes. It listens on localhost only.

## Only looking?

One command starts a server to try out:

```sh
docker run --rm -p 127.0.0.1:9000:9000 noglobe/noglobe:0.10.1 --try
```

or, with the program installed, `noglobed --try`. It prints an address and a password; there
is no second factor to set up. **Everything in it is deleted when it stops.** For data you want to
keep, go on with step 1.

## 1. Start the server

**With Docker**, on any system:

```sh
docker run --rm -v noglobe-config:/etc/noglobe -v noglobe-data:/data \
  --entrypoint noglobe noglobe/noglobe:0.10.1 \
  setup --disk /data/disk1 --listen 0.0.0.0:9000 --without-tls

docker run -d --name noglobe --init --stop-timeout 40 -p 127.0.0.1:9000:9000 \
  -v noglobe-config:/etc/noglobe:ro -v noglobe-data:/data noglobe/noglobe:0.10.1
```

**Or on Linux**, as a service:

```sh
curl -fsSL https://noglobe.io/install.sh | sudo sh
sudo -u noglobe noglobe setup --disk /var/lib/noglobe/disk1
sudo systemctl enable --now noglobed
```

The setup prints the password of the user `root` once. Write it down.

> It also creates the master key, `/etc/noglobe/master.key`. For anything but a test,
> keep a copy of it somewhere else: without it, access keys and encrypted objects cannot
> be read any more.

## 2. Sign in

The S3 API and the web console are both on port 9000.

Open <http://localhost:9000>, sign in as `root`, and set up two-factor authentication
with an authenticator app when asked. Keep the recovery codes.

**First steps** on the overview leads you to a first bucket, a first file and an access key.

## 3. Store something

In the console: **Buckets**, **Create bucket**, and drop files into it.

With S3 tools: create a key under **My access keys**, then

```sh
export AWS_ACCESS_KEY_ID=NK... AWS_SECRET_ACCESS_KEY=... AWS_DEFAULT_REGION=us-east-1
aws --endpoint-url http://localhost:9000 s3 mb s3://photos
aws --endpoint-url http://localhost:9000 s3 cp cat.jpg s3://photos/
aws --endpoint-url http://localhost:9000 s3 ls s3://photos
```

For applications, create a separate user with a policy instead of using root:
see [Users and policies](Users-and-policies.md).

## Next

- [Installation](Installation.md): packages, own disks, TLS, upgrades
- [Cluster](Cluster.md): keep working when a machine fails
- [Clients and SDKs](Clients.md): settings for common tools
