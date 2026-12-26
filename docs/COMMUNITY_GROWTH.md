# Finding and keeping contributors

How noglobe becomes a project that others work on. Honest work only: no bought stars, no invented
contributors, no mass messages, no claims that the tests do not support. The project is young and
says so; for many people that is the reason to join.

## What has to be there first

| | Where |
|---|---|
| A stranger can build and test it within an hour | [DEVELOPMENT.md](DEVELOPMENT.md) |
| It is clear what is wanted and what is not | [roadmap](implementation/roadmap.md), [limits](wiki/Limits.md) |
| Questions get answers | Discussions, within three days |
| There are three to five open tasks for beginners | the label `good first issue` |

The last one matters most and is the owner's to do: open issues for real tasks only, after checking
that they still exist.

## A good first issue

It can be done in an evening without knowing the whole system. It says:

- what is wrong or missing, and how to see it;
- which file to start in, and which test to look at;
- what counts as done;
- who answers questions.

Where such tasks usually are: messages of errors that do not say what to do, missing examples in
the documentation, S3 answers that differ in detail from the S3 documentation, tests for an edge
that is only described, texts and accessibility of the console. Stored data, Raft and cryptography
are never a first task. If nobody answers for two weeks after somebody took one, it is free again.

## Whom it can interest, and with what

**Rust developers.** A workspace without `unsafe`, with crash tests and a console compiled into the
binary. Show one problem and how it is solved, with the code: a post on
[users.rust-lang.org](https://users.rust-lang.org) or r/rust, or a proposal to
[This Week in Rust](https://github.com/rust-lang/this-week-in-rust), which also lists open tasks
in its "Call for Participation".

**Engineers of distributed systems.** They want to know what happens when something breaks. The
[decision records](adr/README.md), [recovery](architecture/recovery.md) and
[consistency](architecture/consistency-and-durability.md) are written for them. Ask for criticism
of one decision instead of attention for the project, and publish what the
[chaos tests](../tests/chaos) find, also when it is unpleasant.

**DevOps and infrastructure engineers.** Give them something to run: the image, the packages,
[compose and Kubernetes files](../deploy), Prometheus and a Grafana board. Their reports from real
machines (distributions, file systems, proxies, backup tools) are worth as much as code. Ask for
them, and name the reporters in the changelog.

**People who write.** Documentation counts as a contribution like any other: same credit, quicker
review. Every page of the documentation leads to its source. Translations only when somebody
promises to keep them up to date.

**Users of the libraries.** Each of the nine languages has its own community. An example for a
framework they use (Spring, Django, Laravel, Rails) helps them more than an announcement.

## From the first visit to the third contribution

1. The README says in a minute what it is and what it cannot do.
2. [CONTRIBUTING.md](../CONTRIBUTING.md) leads to a running server and a first pull request.
3. The first pull request gets a friendly answer within three days, with the reason for each wish.
4. The merge says thank you, and names a next task that fits.
5. The release notes name everybody who took part; GitHub lists them.
6. After several contributions: the role *Triage*, see [MAINTAINERS.md](MAINTAINERS.md).

## Staying healthy

- The [code of conduct](../CODE_OF_CONDUCT.md) applies to everyone, the owner first.
- "No" comes early, with a reason, and about the change, never about the person.
- Decisions are written down in an issue or a decision record, not in private chats.
- Discussions are for questions and ideas, issues for work that somebody can finish. Move what is
  in the wrong place instead of closing it.

## Telling people about news

| When | What | Where |
|---|---|---|
| Every release | what is new for users, what an administrator has to do | GitHub release, Discussions "Announcements" |
| A larger step | an article about one problem and its solution, with numbers that can be repeated | website, then one place where it fits |
| A mistake that hurt | what happened, who is affected, what changed | the same places, as soon as it is fixed |

Always say that you work on the project when you write about it elsewhere.

## Is it working?

Look once a month: days until the first answer, contributors who came back a second time, open
"good first issue" tasks, questions that were answered by somebody else than the owner. Stars say
little about it.
