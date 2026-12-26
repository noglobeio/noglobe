# Branches

| Branch | Holds | Changes through |
|---|---|---|
| `develop` | what the next release will be; tested, never published | pull requests, each squashed into one commit |
| `main` | what is released; packages, image, wiki, website and libraries come from here | a pull request from `develop`, or an urgent fix from `hotfix/…`, as a merge commit |

So nothing on the website or on Docker Hub speaks of something that nobody can install yet.

## A contribution

```mermaid
flowchart LR
  F["Branch in your fork"] --> P["Pull request<br>to develop"] --> C["Automatic checks"] --> R["Review and approval<br>by the owner"] --> M["Merge by the owner"]
```

Name the branch after what it does:

| Name | For |
|---|---|
| `feature/feature-name` | something new |
| `fix/bug-name` | something that did not work |
| `docs/documentation-name` | documentation only |
| `refactor/component-name` | the same behaviour, better code |
| `test/test-name` | tests only |

The name is a help for people and is not checked. One pull request has one subject. If
`develop` has moved and there is a conflict, merge it into your branch
(`git fetch upstream && git merge upstream/develop`); do not force-push during a review.

## A release

```mermaid
flowchart LR
  D["develop"] --> P["Pull request<br>to main"] --> C["Checks, and a trial run"] --> A["Approval and merge<br>by the owner"] --> W["The workflow tags<br>and publishes"]
```

The steps are in [RELEASE_PROCESS.md](RELEASE_PROCESS.md). The check `version` refuses every
other branch, and every fork, as a source for `main`.

## An urgent fix

1. Make `hotfix/what-it-fixes` from `main`, with the fix, a test and a higher patch version.
2. Open the pull request against `main` and merge it with a merge commit.
3. Merge `main` back into `develop` on the same day, or the next release loses the fix.

## Never

- A branch called `master`, or other long-lived branches.
- Squashing `develop` into `main`: the two would drift apart and conflict at every release.
- Deleting `develop` after a release. "Automatically delete head branches" stays off in the
  settings, because GitHub would delete it when the release is merged.
- Making or moving a version tag by hand.

The client libraries have the same two branches. The website has only `main`.
