# Changes

Versions follow [semantic versioning](https://semver.org). While they start with 0, a
minor version may change behaviour; this file says so. Disks written by an older version
can always be read by a newer one, not the other way round.

## 0.10.1, January 2027

**Added**

- **Grafana dashboard** in `deploy/grafana/noglobe.json`: requests, errors, response times, disks,
  nodes, repairs, events and sign-ins.
- **Podman with systemd** (Quadlet) in `deploy/podman`, and **Traefik** with a certificate in
  `deploy/compose/traefik.yaml`.
- **Helm chart:** an optional Ingress with `ingress.enabled`.
- **`noglobe disk verify --json`** prints the result as one JSON document, for scripts and
  monitoring.
- The documentation shows how to manage buckets with Terraform, and which resources work.
- Fuzzing of the parsers that read requests, in `fuzz/`.

**Changed**

- **The systemd service of the packages is shut in more tightly:** system calls that a server does
  not need are refused, and it can no longer see other processes, the kernel log or the clock.
  `systemd-analyze security` now gives 1.5 instead of 3.6. Data directories can still be anywhere.

**Fixed**

- **Tags sent along with CreateBucket are kept.** Terraform and new SDKs do that; the tags were
  dropped without a word. They need the permission `s3:PutBucketTagging`.
- An XML document with a zero byte in it is refused. It was accepted, for example in the prefix of a
  lifecycle rule, and could not be read back.
- **Damage to a write in the last second before a crash is noticed too.** A write that a power
  failure cut short leaves sectors of zeros. When the end of the metadata log is damaged and has
  none, the server now refuses to start instead of dropping the record with a warning. Writing is
  as fast as before.

## 0.10.0, January 2027

**Added**

- **Access log.** With `access = true` under `[log]`, every S3 request leaves one line: who asked for
  what, from where, the status, the time and the bytes. Signatures and the tokens of links are never
  in it. It is off by default.
- **More metrics:** bytes received and sent, sign-ins by result, locked accounts, refused requests,
  and when the TLS certificate ends. Alert rules for Prometheus, with what to do about each, are in
  `deploy/prometheus/alerts.yaml`.
- **Audit log:** a refused S3 request is recorded with the address of the client and the request ID.
  [Monitoring](docs/wiki/Monitoring.md) lists all audit events.
- **Search in the console:** find files and folders by the beginning of their name, also in folders
  with more files than one page shows.
- **Shell completions** with `noglobe completions bash`, `zsh` or `fish`, and manual pages in the
  packages for Debian and RPM systems.
- The documentation shows how to back up with restic.

**Fixed**

- **Browser uploads keep to the smallest size of their policy.** A large upload that is stored while
  it arrives was accepted although it was smaller than `content-length-range` allows. A file that is
  too small is now always refused, with `EntityTooSmall` instead of `EntityTooLarge`.
- `noglobed` without a configuration says that `noglobe setup` comes first.

Thanks to [@wrvnnull](https://github.com/wrvnnull), who made the check of our shell scripts, the
first contribution from outside.

## 0.9.1, January 2027

**Fixed**

- **Damage to the last confirmed write is noticed.** When the disk damaged the end of the metadata
  log, the server could take the last confirmed write for one that a power failure had cut short,
  drop it and start with only a warning in its log. It now notes how far the log is on disk as soon
  as no writes come for a second, and refuses to start if anything before that place is missing.
  Only a write in the last second before a crash can still be mistaken.

## 0.9.0, January 2027

**Added**

- **`noglobed --try`** starts a server to look around in, with one command and no setup:
  `docker run --rm -p 127.0.0.1:9000:9000 noglobe/noglobe --try`. It works in a new temporary
  directory, prints a random password, does not ask for a second factor, and deletes everything
  when it stops. No configuration file can switch this on for a real server.
- **Virtual-hosted addresses.** With `domains = ["s3.example.com"]` under `[s3]`,
  `https://photos.s3.example.com/cat.jpg` is `cat.jpg` in the bucket `photos`, so applications work
  that cannot switch to path style. It needs wildcard DNS and a wildcard certificate. The console is
  not reachable on the hosts of buckets.
- **First steps** on the overview of the console: a bucket, a file, an access key. The card goes
  away when all three are done.

## 0.8.0, December 2026

**Added**

- **Upload forms from the console.** *Upload form* on the page of a bucket makes the HTML of a form
  with which visitors of a website, without an account, send files into one folder, up to a size
  and a date you choose. Each form has a key of its own that can only store files in this folder;
  deactivate the key and the form ends.

**Changed**

- **Browser uploads (POST) are streamed**, so they may be as large as their policy allows; they
  were limited to 64 MiB. In a bucket with default encryption the limit stays.
- Console: the PDF icon matches the others, and the cards of the overview have one height.

Nothing changes on disk. In a cluster, update one node after the other.

## 0.7.3, December 2026

**Changed**

- **The interface icons are now the Lucide set.** 72 of the 76 console icons are replaced with
  their Lucide equivalents (single-stroke, rounded); the four brand or domain icons with no
  Lucide match stay custom (buckets, s3-api, superblock, file-pdf). No behaviour changes.

Nothing changes on disk. In a cluster, update one node after the other.

## 0.7.2, December 2026

**Changed**

- **The web console is recoloured and refreshed.** A single emerald accent replaces the
  steel-blue one in both themes, and the 76 interface icons gain rounded line caps and joins
  (the Lucide style). The brand mark is emerald to match. No behaviour changes.

Nothing changes on disk. In a cluster, update one node after the other.

## 0.7.1, December 2026

**Security**

- The published container image now builds on `gcr.io/distroless/cc-debian13` instead of
  `cc-debian12`. The Debian 12 base still carried fixed glibc (CVE-2026-136270) and OpenSSL
  (CVE-2026-84782) HIGH advisories that the upstream rebuild had not picked up; the Debian 13
  base does not. The server binary is unchanged and runs on the newer glibc.

Nothing changes on disk.

## 0.7.0, December 2026

**Added**

- **Browser uploads (S3 POST uploads).** A web application signs a POST policy and the visitor's
  browser uploads a file straight to a bucket, without the file passing through the application
  and without giving the browser a key. The policy's conditions (`eq`, `starts-with`,
  `content-length-range`) and expiry are enforced. Up to 64 MiB for now; larger files use
  PutObject or multipart (ADR-027).
- **GetObjectAttributes** (`GET /B/K?attributes`): ETag, checksum, size, storage class and the
  part count, as XML without the body.

Nothing changes on disk. In a cluster, update one node after the other.

## 0.6.0, December 2026

**Added**

- **Signed images.** Every published container image now carries a keyless cosign signature in
  the public transparency log, SLSA build provenance and an SBOM; the SBOM is also a file on each
  release. `Installation` shows how to verify. A step towards running noglobe where supply-chain
  proof is required.
- **Helm chart** for Kubernetes, under `deploy/helm/noglobe`, and `noglobe setup` gained
  `--password-file` and `--skip-if-configured` so it is idempotent and needs no shell — the
  distroless image has none.
- **S3 PublicAccessBlock and GetBucketPolicyStatus** (`?publicAccessBlock`, `?policyStatus`),
  mapped to noglobe's model: they gate the public-sharing feature, since a bucket policy here never
  grants anonymous access.
- Configurable **Raft timings** under `[cluster]` (`heartbeat_ms`, `election_timeout_min_ms`,
  `election_timeout_max_ms`), for slow or shared machines that otherwise change leader too often.
- `s3.trusted_proxies`: behind a reverse proxy, the login throttle and audit log now see the real
  client address (from `X-Forwarded-For`/`X-Real-IP`) instead of the proxy's, when the proxy is
  trusted. Empty by default, so a direct client still cannot forge its address.

**Documentation**

- S3 client compatibility (path-style addressing, AWS CLI and rclone configuration).

Nothing changes on disk. In a cluster, update one node after the other.

## 0.5.2, December 2026

**Changed**

- The container image is now built on a distroless base (glibc, libgcc and CA certificates only),
  with no shell, package manager or perl. The vulnerabilities that scanners reported against the
  Debian base packages, none of which were in noglobe itself, are gone, and the attack surface is
  smaller. The image still runs as the non-root user `10001` and behaves the same.
- Console typography: numbers in tables, stats and meters line up (tabular figures), with finer
  rendering on Firefox/macOS.

Nothing changes on disk. In a cluster, update one node after the other.

## 0.5.1, December 2026

**Fixed**

- Replication to another site with **Copy the objects that exist already**: a file that was changed or deleted at the very
  moment the existing ones were being listed could be sent again in its older version. The other site
  then showed the older content, or a file that was deleted here. The data at the source was never
  affected. If you switched on such a rule while files were being written, compare the two buckets, for
  example with `rclone check`, and copy what differs

Nothing changes on disk. In a cluster, update one node after the other.

## 0.5.0, December 2026

For applications that give files to people.

**New**

- Files that end by themselves: an upload says how long to keep the file, in the console with
  **Keep for**, in a library with `expiresIn`, or with the header `x-noglobe-expires-in`. From that
  moment nobody can read it, and the server deletes it within seconds
- Links made by applications (presigned `GET`) can work for up to 366 days instead of 7. People who
  open one that has ended see a page that says so
- **Connect an application** on the page of a bucket: an access key for this bucket only, and the
  first lines of code in nine languages
- The management API accepts access keys, so programs need no password, no second factor and no
  session. Users and the deployment need a key whose own policy names the `iam:` or `admin:` actions;
  a key made for files, even one that allows `*`, administers nothing

**Changed**

- The libraries are new. `NoglobeClient` stores files and makes links, `NoglobeAdmin` administers;
  both take an access key. `login`, `logout` and everything around them are gone, and several calls
  have clearer names, such as `createAccessKey` and `setBucketPolicy`. Version 0.4 of a library keeps
  working with this server
- Nobody can make an access key with `iam:` or `admin:` rights that they do not have themselves
- The console asks how long to keep files before it uploads them
- The Security center no longer warns about keys of root that have a policy of their own

**Upgrading a cluster:** update all nodes, one after the other. Uploads with an end are refused until
every node has the new version.

## 0.4.0, December 2026

The first public release.

**New**

- Tags for buckets and objects, which lifecycle rules can select by
- Sharing: links that end by themselves, and public files, folders or buckets. Everything
  stays private until somebody shares it, and one setting switches it off
- CORS for web pages that talk to buckets directly
- Notifications: signed web hooks when objects are created or deleted
- Replication of buckets to a second site, another noglobe or a different S3 server
- Encryption with a key of the client (SSE-C), and a KMS for the master key
- Regular checks of all stored data, and spreading data evenly over new nodes and disks
- Objects of up to 48.8 TiB. The console sends large files in parts, several at a time, and
  repeats a part when the connection breaks
- The free space of each disk in the console and the metrics
- Packages for Debian, Ubuntu, RHEL, Fedora and SUSE, a Docker image, an install script,
  and `noglobe setup`, which sets up a server in one step
- Libraries for the management API in nine languages: JavaScript, Python, Go, Rust, Java,
  C#, PHP, Ruby and Swift
- Roles in the console: pages and buttons appear only for those whose policies allow them,
  with the new built-in policies `StorageAdmin` and `SecurityAudit`

**Safer**

- After a change of the master key, new access keys and two-factor secrets are sealed with
  the new key. Until now they were still sealed with the oldest one
- A full disk no longer stops the server: uploads are refused with `507 InsufficientStorage`
  while there is still room to delete
- Nobody can hand out or take over administrative rights that they lack. Before, an
  `IamAdmin` could make themselves a full administrator
- Two-factor authentication is demanded at the first sign-in for everyone with any
  administrative right, also if it covers only their own user

**Faster**

- Payloads up to 16 KiB are written once instead of twice: 1.5 to 1.7 times the uploads
  per second for 4 KiB objects, and a quarter of the data written to disk
- A download of a very large object no longer needs memory for each MiB of it, and the
  description of an object that came in parts is up to 8 times smaller
- Large downloads read ahead: 2.7 times the speed for a single stream of 256 MiB

**To know before upgrading from 0.3**

- There is no way back: 0.3 cannot open data that 0.4 has written. Upgrade the nodes of a
  cluster one after the other.
