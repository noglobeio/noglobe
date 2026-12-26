# How security reports are handled

Reporting: [SECURITY.md](../SECURITY.md). This page is for maintainers, and for everyone who
wants to know what happens to a report.

## From the report to the fix

| Step | When |
|---|---|
| Somebody reports it through [a private report](https://github.com/noglobeio/noglobe/security/advisories/new) | |
| An answer: received, and who looks at it | within a week |
| Repeat it, find the affected versions, rate it with CVSS in the advisory | first |
| Fix it in the private fork of the advisory, never in a public pull request | by severity |
| Release the fix; the changelog names the problem without the way to use it | as a patch version |
| Publish the advisory, ask GitHub for a CVE number, thank the reporter by name if they like | after the release |

If the weakness is already being used, tell users at once how to protect themselves, and publish
the fix afterwards. Until the advisory is public, nothing about it goes into issues, commit
messages, branch names or chat. A private fork runs no workflows: run the checks from
[DEVELOPMENT.md](DEVELOPMENT.md) yourself before the release.

A report that arrives as a public issue: copy what is needed into a private advisory, hide or
delete the text, and thank the author.

## What watches the repository

| | |
|---|---|
| Secrets | GitHub scans the repository and refuses a push that contains a known kind of key |
| Dependencies | Dependabot reports weaknesses, and opens grouped updates once a week |
| Pull requests | the workflow *Dependencies* refuses new ones with a known weakness or a licence that does not fit |
| Code | the workflow *Code scanning* runs CodeQL over Rust, TypeScript and the workflows |
| Attacks | [tests/security](../tests/security/README.md), started by hand before a release that touches sign-in, policies or signatures |

Dependency updates: patch and minor versions when green; for major ones read the changelog. A
security update goes first, on the same day if the weakness can be reached.

## Workflows

- Every workflow has `permissions` with the least it needs.
- Workflows never use `pull_request_target`. Code from a fork gets no secrets.
- Secrets exist only in jobs that run on `main`.
- Actions are named by commit, with the version as a comment. Dependabot updates both. Only actions
  of GitHub and Docker are in use; another one needs a reason.

## A secret got out

1. Make it invalid where it was issued. Deleting it from Git is not enough.
2. Issue a new one and put it into the secrets of the repository.
3. Look at what it was used for since then: releases, images, packages.
4. If users are affected, publish an advisory.
