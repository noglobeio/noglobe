# Releases

Everything is published by GitHub Actions, and only from `main`. **Raising the version is the
release:** the merge that brings a higher version publishes it, any other merge publishes nothing.
Only the owner merges into `main`, so that merge is the approval.

## Versions

[Semantic versioning](https://semver.org): `MAJOR.MINOR.PATCH`. Before 1.0 a minor version (0.5)
may change behaviour or the API, and [CHANGELOG.md](../CHANGELOG.md) says so; a patch (0.4.1) only
fixes. A newer server always reads the disks of an older one. Each client library counts for itself.

A published version is never replaced and its tag never moved. If something is wrong, publish the
next one.

## The server

1. `develop` is green, the macOS tests included. Try the upgrade of a running cluster of the
   previous version, node by node. The workflow *Release*, started by hand with "try", builds
   everything and publishes nothing.
2. A pull request into `develop` raises the version with
   `node packaging/set-version.mjs 0.5.0`, which changes every file that names it, and says in
   [CHANGELOG.md](../CHANGELOG.md) what changed and what an administrator has to do.
3. Open a pull request from `develop` to `main`, named "Release 0.5.0". The owner merges it with a
   merge commit.
4. The workflow builds the packages, starts the image once, pushes it to Docker Hub, makes the tag
   and the GitHub release with the notes from the changelog, updates the page on Docker Hub, and
   checks that `latest` is this version everywhere. If it stops halfway, "Re-run failed jobs" goes
   on.
5. Check that `develop` still exists, and install the new version once yourself.

The page on Docker Hub is [docs/docker-hub.md](docker-hub.md): every merge into `main` brings it up
to date. Do not edit it on Docker Hub.

## A client library

1. Change it in `clients/`, and raise its version there in the same pull request. The check
   `libraries` fails if you forget.
2. After the merge into `main`, noglobe-sync opens a pull request into `develop` of the library's
   repository.
3. Merge it when `test` is green. Then open one from `develop` to `main`, named "Release 0.5.0", and
   merge it with a merge commit: that publishes the library. The workflows of a library live only
   in its own repository, the sync leaves them alone.

| Repository | Version in | Goes to |
|---|---|---|
| noglobe | `Cargo.toml` | GitHub release, Docker Hub |
| noglobe-js | `package.json` | npm |
| noglobe-python | `pyproject.toml` | PyPI |
| noglobe-csharp | `src/Noglobe.csproj` | NuGet |
| noglobe-java | `build.gradle.kts` | Maven Central |
| noglobe-ruby | `noglobe.gemspec` | RubyGems |
| noglobe-rust | `Cargo.toml` | crates.io |
| noglobe-go, noglobe-php, noglobe-swift | `VERSION` | the tag is the release |

## Trying a version before the release

There are no published pre-releases: the version check accepts only `1.2.3`, and everything that is
published becomes `latest`. To try what is coming, build `develop` ([DEVELOPMENT.md](DEVELOPMENT.md)).

## When a release is bad

1. **Say so first.** Put a warning at the top of its GitHub release and in an issue.
2. **Go forward.** Fix it on `hotfix/…` with a higher patch version. This is the normal way,
   because a published version stays and an older server may not be able to read what a newer one
   has written.
3. **Going back** to the previous version is only safe if the changelog says that the formats on
   disk did not change. A server that does not know a format refuses to open the disk; it does not
   damage it. Otherwise restore the [backup](wiki/Backup-and-recovery.md) that was made before the
   upgrade.
4. **A library:** publish a fixed version. Where the catalogue allows it, mark the bad one:
   `npm deprecate`, `cargo yank`, "yank" on PyPI and RubyGems, "unlist" on NuGet. Maven Central
   versions stay for good.
