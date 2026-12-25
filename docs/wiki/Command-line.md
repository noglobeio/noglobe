# Command line

Two programs: `noglobed` is the server, `noglobe` prepares and checks it.

## `noglobed`

```
noglobed --config /etc/noglobe/noglobe.toml
noglobed --config ... --check-config     # check settings and disks, then exit
```

`SIGTERM` or Ctrl-C stops it cleanly: it finishes running requests for up to 30
seconds first.

## `noglobe`

| Command | Purpose |
|---|---|
| `disk format PATH --confirm PATH [--cluster-id ID]` | Prepare an empty directory. Refuses anything that is not empty |
| `disk inspect PATH [--json]` | Show both copies of the superblock. Safe on a running server |
| `disk verify PATH [--quarantine]` | Check every chunk on a disk; the server must be stopped. `--quarantine` moves damaged chunks aside, it never deletes. Exit code 4 means damage was found |
| `admin bootstrap --config FILE (--generate-password \| --password-stdin) [--user NAME]` | Create the first user and the master key, once |
| `admin ready [--admin HOST:PORT]` | Exit code 0 if the server is ready; for health checks |
| `cluster certs DIR --nodes 1,2,3 [--days N]` | Create the cluster's certificates; existing files are kept |

Every command explains itself with `--help`.
