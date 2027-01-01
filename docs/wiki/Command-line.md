# Command line

Two programs: `noglobed` is the server, `noglobe` prepares and checks it.

## `noglobed`

```
noglobed --config /etc/noglobe/noglobe.toml
noglobed --config ... --check-config     # check settings and disks, then exit
noglobed --try                           # a server to try out; its data is deleted when it stops
```

`SIGTERM` or Ctrl-C stops it cleanly: it finishes running requests for up to 30
seconds first.

## `noglobe`

| Command | Purpose |
|---|---|
| `setup --disk DIR [--disk DIR] [--listen IP:PORT] [--tls-cert FILE --tls-key FILE] [--config FILE]` | Set up a new single server: configuration, disks and the root user. It takes only empty directories and replaces no file |
| `disk format PATH --confirm PATH [--cluster-id ID]` | Prepare an empty directory. Refuses anything that is not empty |
| `disk inspect PATH [--json]` | Show both copies of the superblock. Safe on a running server |
| `disk verify PATH [--quarantine] [--json]` | Check every chunk on a disk; the server must be stopped. `--quarantine` moves damaged chunks aside, it never deletes. Exit code 4 means damage was found |
| `admin bootstrap --config FILE (--generate-password \| --password-stdin) [--user NAME]` | Create the first user and the master key, once |
| `admin master-key show --config FILE` | List the keys in the master key file, without the keys themselves |
| `admin master-key add --config FILE` | Add a new key that is not used yet |
| `admin master-key activate ID --config FILE` | Use key ID for everything new. See [Changing the master key](Security.md#changing-the-master-key) |
| `admin master-key wrap --config FILE` | Let the [key management service](Configuration.md#securitykms) encrypt the keys in the file; `unwrap` reverses it |
| `admin ready [--admin HOST:PORT]` | Exit code 0 if the server is ready; for health checks |
| `cluster certs DIR --nodes 1,2,3 [--days N]` | Create the cluster's certificates; existing files are kept |

With `disk verify --json`, exit code 0 (healthy) or 4 (damaged) yields one JSON
report on stdout, for example `{"checked":3,"damaged":[]}`. `checked` includes
damaged chunks. Each entry in `damaged` has an `id`, an `error` and
`quarantined_to`: the path relative to the disk root if moved, otherwise `null`.
For other exit codes, use stderr instead of treating stdout as a complete report.

Every command explains itself with `--help`.
