# Maintaining noglobe

How changes get in, who decides, and what the repository enforces. For contributors:
[CONTRIBUTING.md](CONTRIBUTING.md).

## The branches

| Branch | Holds | Changes through |
|---|---|---|
| `develop` | what the next release will be; always tested, never published | pull requests, each squashed into one commit |
| `main` | what is released; packages, image, wiki, website and libraries come from here | a pull request from `develop`, or an urgent fix from `hotfix/…`, as a merge commit |

So nothing on the website or on Docker Hub speaks of something that nobody can install yet.
After a `hotfix/…`, merge `main` back into `develop` on the same day. Tags are made by the
release workflow, never by hand. The libraries have the same two branches. The website has only
`main`.

## What GitHub enforces

| Rule | Where |
|---|---|
| `main` and `develop` change through pull requests only; no force pushes, no deletion | every public repository |
| One approval from an owner in [CODEOWNERS](.github/CODEOWNERS); new commits cancel it | every public repository |
| All review conversations are resolved | every public repository |
| `test (ubuntu-latest)`, `docs`, `version`, `libraries` and `agreement` have passed | noglobe |
| `main` takes only `develop` and `hotfix/…` (check `version`), as merge commits | noglobe and the libraries |
| Squash merge only: one pull request is one commit, its title the message | `develop`, and `main` of the website |
| Version tags (`v*`) are never moved or deleted | every public repository |
| `version`: not lower than the last release; in a library, changed code needs a higher one | every repository that publishes |
| Workflows of outside contributors wait for a maintainer's click | every public repository |

Administrators can pass these rules, because GitHub lets nobody approve their own pull
request and there is one maintainer. **With a second maintainer, change the bypass of the
rulesets `main` and `develop` to "for pull requests only".** Until then: a change to stored data,
authentication or cryptography goes through a pull request even if the author is the
maintainer, and is merged a day later at the earliest, after reading it again.

The macOS tests run after the merge, because GitHub has few machines for them. Look at them
before a release.

## From a pull request to a merge

1. **Within three days, answer**, even if only to say when you will look. Label it.
2. **Is it wanted?** A new feature needs an issue in which a maintainer agreed. Without one,
   ask for it before reviewing any code. Declining early is kinder than after ten rounds.
3. **Before you let the workflows run** for somebody from outside, read changes to
   `.github/`, `build.rs`, `package.json`, `Cargo.toml` and scripts: that code will run.
4. **Read it** with the list below. Say what must change and what is only a wish
   ("nit:").
5. **Merge** with "Squash and merge" once it is green and approved. The title says what the
   change does: `Lifecycle rules skip objects on hold`.
6. **Close** what has waited 30 days for its author, with thanks; it can be reopened.

## What a reviewer looks for

| Change | Needs |
|---|---|
| Documentation, texts | one read; the links work |
| Console | a screenshot in dark and light; only shared components of `ui.tsx` |
| S3 API | behaviour as in the S3 documentation, a test with a real client |
| Stored data, Raft, chunks | a test that dies in the middle; old data stays readable; a record in `docs/adr` if the format changes |
| Sign-in, policies, encryption | a test of what must be **refused**; no secret in logs or errors |
| New dependency | why not without it; its licence (MIT, Apache-2.0, BSD and the like; nothing that forbids the commercial licence); who maintains it |
| Client libraries | made in `clients/` here and copied to their repositories; generated files through the generator |

Refuse always: `unsafe`, reading a whole object into memory, answering before the data is on
stable storage, deleting without being asked.

## The contributor agreement

noglobe is sold under a commercial licence too, so **nothing is merged without the
[CLA](CLA.md)**, not even one line. The check `agreement` fails until the box in the pull
request is ticked. Do not tick it for somebody else, and do not copy code from a pull
request whose author has not accepted. Companies whose people contribute regularly should
confirm it in writing.

## Dependencies

Dependabot opens grouped pull requests once a week. Patch and minor versions: merge when
green. Major versions: read the changelog. A security update goes first, the same day if the
weakness can be reached.

## Security reports

They come in private, see [SECURITY.md](SECURITY.md). Fix them in the private fork of the
advisory, not in a public pull request; release; then publish the advisory. Thank the
reporter by name if they like.

## A release

Everything is published by GitHub Actions, and only from `main`. **Raising the version is
the release:** the merge that brings a higher version publishes it, any other merge
publishes nothing.

**The server**

1. `develop` is green, the macOS tests included. Try the upgrade of a running cluster of the
   previous version, node by node. The workflow *Release*, started by hand with "try",
   builds everything and publishes nothing.
2. A pull request into `develop` raises the version with `node packaging/set-version.mjs 0.5.0`, which
   changes every file that names it, and says in [CHANGELOG.md](CHANGELOG.md) what changed
   and what an administrator has to do.
3. Open a pull request from `develop` to `main`, named "Release 0.5.0", and merge it with a merge
   commit. The workflow builds the packages, starts the image once, pushes it to Docker
   Hub, makes the tag and the release, updates the page on Docker Hub and checks that
   `latest` is this version everywhere. If it stops halfway, "Re-run failed jobs" goes on.

The page on Docker Hub is [docs/docker-hub.md](docs/docker-hub.md): every merge into
`main` brings it up to date. Do not edit it on Docker Hub.

**A client library**

1. Change it in `clients/`, and raise its version there in the same pull request. The check
   `libraries` fails if you forget.
2. After the release of the server, noglobe-sync opens a pull request into `develop` of the
   library's repository.
3. Merge it when `test` is green. Then open one from `develop` to `main`, named "Release 0.5.0",
   and merge it with a merge commit: that publishes the library. The workflows of
   a library live only in its own repository, the sync leaves them alone.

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

A published version is never replaced. If something is wrong, publish the next one. Before
1.0 a minor version (0.5) may change the API, a patch (0.4.1) only fixes. The libraries
count for themselves.

## New maintainers

After several good contributions and reviews: first the role *Triage*, then *Write*. Two
factors are required. Few people are administrators; nobody shares an account or a token.
