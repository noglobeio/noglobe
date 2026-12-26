# Maintaining noglobe

How changes get in, who decides, and what the repository enforces. For contributors:
[CONTRIBUTING.md](CONTRIBUTING.md).

## What GitHub enforces

| Rule | Where |
|---|---|
| `main` changes through pull requests only; no force pushes, no deletion | every public repository |
| One approval from an owner in [CODEOWNERS](.github/CODEOWNERS); new commits cancel it | every public repository |
| All review conversations are resolved | every public repository |
| `test (ubuntu-latest)`, `docs` and `agreement` have passed | noglobe |
| Squash merge only: one pull request is one commit, its title the message | every public repository |
| Only administrators make version tags (`v*`), so only they can publish a release | every public repository |
| Workflows of outside contributors wait for a maintainer's click | every public repository |

Administrators can pass these rules, because GitHub lets nobody approve their own pull
request and there is one maintainer. **With a second maintainer, change the bypass of the
ruleset `main` to "for pull requests only".** Until then: a change to stored data,
authentication or cryptography goes through a pull request even if the author is the
maintainer, and is merged a day later at the earliest, after reading it again.

The macOS tests are not required, because GitHub sometimes has no machine for them. Look at
them before a release.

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

1. `main` is green, the macOS tests included. [CHANGELOG.md](CHANGELOG.md) names what changed
   and what an administrator has to do.
2. Version numbers in `Cargo.toml` and `clients/`; upgrade a running cluster of the previous
   version, node by node.
3. Tag `vX.Y.Z`. The workflow builds packages, image and release; a release in a library's
   repository sends it to its registry.
4. A published version is never replaced. If something is wrong, publish the next one.

Versions: before 1.0 a minor version (0.5) may change the API, a patch (0.4.1) only fixes.

## New maintainers

After several good contributions and reviews: first the role *Triage*, then *Write*. Two
factors are required. Few people are administrators; nobody shares an account or a token.
