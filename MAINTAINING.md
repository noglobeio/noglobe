# Maintaining noglobe

The way to everything a maintainer needs. For contributors: [CONTRIBUTING.md](CONTRIBUTING.md).

| | |
|---|---|
| [Branches](docs/BRANCHING_STRATEGY.md) | `develop` for changes, `main` for releases, `hotfix/…` for urgent fixes |
| [Branch protection](docs/BRANCH_PROTECTION.md) | what GitHub enforces, who can merge, and why the owner can pass the rules |
| [Review](docs/CODE_REVIEW.md) | from a pull request to a merge, what a reviewer looks for, the contributor agreement |
| [Releases](docs/RELEASE_PROCESS.md) | the server, the libraries, versions, what to do when one is bad |
| [Security](docs/SECURITY_PROCESS.md) | reports, alerts, dependencies, secrets |
| [Maintainers](docs/MAINTAINERS.md) | who they are, roles, what to look at and how often |
| [Community](docs/COMMUNITY_GROWTH.md) | finding contributors, good first issues, telling people about news |
| [Organization](docs/ORGANIZATION_GOVERNANCE.md) | settings, rules for every repository, a new repository |

## In short

- Everything goes through a pull request into `develop`, with green checks and the owner's approval.
- Only the owner merges into `develop` and `main`. A merge into `main` that raises the version
  publishes it.
- Nothing is merged without the [CLA](CLA.md).
- Security problems are handled in private until the fix is released.
- A published version is never replaced, a version tag never moved.
