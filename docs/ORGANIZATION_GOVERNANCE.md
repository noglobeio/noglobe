# Governance of the organization

How [noglobeio](https://github.com/noglobeio) is run, and what every repository in it has to have,
the client libraries included.

## Principles

1. One owner decides, merges and publishes. Everybody can propose.
2. Contributors need no access. They work in forks.
3. GitHub enforces the rules; documents only explain them.
4. Every right is the smallest that does the work, for people, workflows and apps.

## Settings of the organization

The target. Only the owner changes them, and checks them every three months.

| Setting | Target | Why |
|---|---|---|
| Owners | one person; a second one only on purpose | whoever is owner can pass every rule |
| Base permission | no permission | members get access to a repository through a team or not at all |
| Two factors | required for everyone | a stolen password must not be enough |
| Creating repositories | owners only | nothing appears under the name without a decision |
| Visibility, deletion, transfer | owners only | a private repository must not become public by mistake |
| Inviting outside collaborators | owners only | access is given in one place |
| Workflow permissions | read only; workflows cannot approve pull requests | |
| Workflows of people from outside | wait for approval every time | their code runs on our account |
| Apps | only `noglobe-sync` (contents and pull requests), on the repositories it needs | |

An owner should have a second way into the account, with the recovery codes in a safe place. Losing
the only owner account means losing the organization.

## Every public repository

| | |
|---|---|
| Branches | `develop` for changes, `main` for releases ([how](BRANCHING_STRATEGY.md)); a website or a profile needs only `main` |
| Rulesets | `main`, `develop` and version tags, as in [BRANCH_PROTECTION.md](BRANCH_PROTECTION.md) |
| Files | README, LICENSE, `.github/CODEOWNERS`, a workflow for tests, one for publishing |
| Security | secret scanning, push protection, private reports, Dependabot |
| Merging | "Automatically delete head branches" is off, or a release deletes `develop` |

Code of conduct, support and security policy come from the repository
[.github](https://github.com/noglobeio/.github) for every repository that has none of its own.

## The client libraries

They are written in `clients/` of the main repository, so that one pull request changes all nine
together. Their own repositories receive copies through pull requests of `noglobe-sync`, and
publish them. Issues and pull requests belong in the main repository. A library's repository
requires the checks `version` and `test`.

## A new repository

1. The owner creates it, private at first, and only if the code cannot live in an existing one: it
   has its own release or its own licence.
2. Copy the files and rules from the table above. Rulesets can be exported from one repository and
   imported into another (Settings, Rules, Rulesets).
3. Choose the names of the required checks once and keep them.
4. Look through the whole history for secrets, then make it public.
5. Add it to the profile of the organization and to [MAINTAINERS.md](MAINTAINERS.md) if somebody
   else looks after it.

## If there are more people

| When | Change |
|---|---|
| Somebody gets *Write* | first "Restrict updates" in the rulesets, so that merging stays with the owner |
| A second maintainer | the owner's bypass becomes "for pull requests only"; owners' changes need the other's approval |
| Many repositories | GitHub Team, which has rulesets for the whole organization |
