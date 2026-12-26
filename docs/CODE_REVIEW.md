# Review

For authors: what will be asked. For reviewers: what to look for.

## The way of a pull request

1. **An answer within three days**, even if only to say when somebody will look. It gets a label.
2. **Is it wanted?** A new feature needs an issue in which a maintainer agreed. Without one, that
   is settled before anybody reviews code. Declining early is kinder than after ten rounds.
3. **The workflows wait** for a maintainer's click if the author is from outside. Before it, read
   the changes to `.github/`, `build.rs`, `package.json`, `Cargo.toml` and scripts: that code will
   run.
4. **The review.** It says what must change and what is only a wish ("nit:"). The author pushes
   more commits; everybody resolves the conversations they opened.
5. **The merge**, by the owner, with "Squash and merge", once it is green and approved. The title
   becomes the commit message: `Lifecycle rules skip objects on hold`. Nothing is merged
   automatically.
6. **Waiting too long:** after 30 days without an answer from the author it is closed, with
   thanks. It can be reopened.

Where a pull request stands is visible on its page: the label, the checks at the bottom, and
"Changes requested" or "Approved".

## What a reviewer looks for

| Change | Needs |
|---|---|
| Documentation, texts | one read; the links work |
| Console | a screenshot in dark and light; only shared components of `ui.tsx` |
| S3 API | behaviour as in the S3 documentation, a test with a real client |
| Stored data, Raft, chunks | a test that dies in the middle; old data stays readable; a record in [docs/adr](adr/README.md) if the format changes |
| Sign-in, policies, encryption | a test of what must be **refused**; no secret in logs or errors |
| New dependency | why not without it; its licence (MIT, Apache-2.0, BSD and the like; nothing that forbids the commercial licence); who maintains it |
| Workflows | the least permissions; no secret in a job that runs code of a pull request; text from strangers only as a variable, never inside a script; actions named by commit |
| Client libraries | made in `clients/` here and copied to their repositories; generated files through the generator |

Refuse always: `unsafe`, reading a whole object into memory, answering before the data is on
stable storage, deleting without being asked.

## The contributor agreement

noglobe is sold under a commercial licence too, so **nothing is merged without the
[CLA](../CLA.md)**, not even one line. The check `agreement` fails until the box in the pull
request is ticked. Do not tick it for somebody else, and do not copy code from a pull request
whose author has not accepted. Companies whose people contribute regularly should confirm it in
writing.
