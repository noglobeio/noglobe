# Branch protection

What GitHub itself enforces for `main` and `develop`. Everyone can read the rules:
[rulesets of the repository](https://github.com/noglobeio/noglobe/rules).

## The rules

| Rule | `main` | `develop` |
|---|---|---|
| Changes through a pull request only | yes | yes |
| One approval, from an owner in [CODEOWNERS](../.github/CODEOWNERS) | yes | yes |
| New commits cancel the approval; the last push needs one from somebody else | yes | yes |
| All conversations are resolved | yes | yes |
| Checks that must pass | `test (ubuntu-latest)`, `docs`, `version`, `libraries`, `agreement` | the same |
| Merge method | merge commit | squash |
| Linear history | no, releases are merge commits | yes |
| Force pushes, deletion | blocked | blocked |
| Who may pass the rules | the owner of the organization | the owner of the organization |

Version tags (`v*`) cannot be moved or deleted.

## Who can merge

Three things together decide it, none of them alone:

1. **Permission.** Merging needs the role *Write* or higher. Contributors work in forks and have
   no role in this repository, so GitHub shows them no merge button.
2. **Rulesets.** They say what a pull request needs before anybody may merge it.
3. **CODEOWNERS.** It says whose approval counts.

CODEOWNERS does not replace the others. It only asks the right person for a review, and only
because the ruleset demands that review. It does not stop somebody with *Write* from pressing the
button once the owner has approved. "One approval" by itself does not mean the owner's approval
either; "Require review from Code Owners" makes it so.

If somebody else ever gets the role *Write*, turn on **Restrict updates** in both rulesets first.
Then only those on the bypass list can merge at all.

## Why the owner can pass the rules

GitHub lets nobody approve their own pull request. With one maintainer, a rule without an
exception would stop every change of that maintainer. So the owner is on the bypass list. For
changes to stored data, authentication or cryptography the owner opens a pull request anyway and
merges it a day later at the earliest, after reading it again.

## Changing the rules

Only administrators of the repository can. When a job of a workflow gets another name, change the
required check at the same time, or every pull request waits for a check that never comes.
