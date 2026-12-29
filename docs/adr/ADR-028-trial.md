# ADR-028: A server to try out, without setup

- **Status:** Accepted
- **Date:** 2026-12-29
- **Refines:** ADR-013

## Context

Someone who wants to see what noglobe is had to run a setup, keep a password, start the
server and set up an authenticator app. Two rules cause most of this, and both stay for
real servers: disks are never formatted without being asked, and administrators need a
second factor.

## Decision

`noglobed --try` starts a server for looking around.

1. **It only touches a directory that it has just made**, with a random name and access for
   its own account only, in the temporary directory of the system. A directory that exists
   is never used, so nothing that belongs to someone can be formatted.
2. **The directory is removed when the server stops**, also when it is stopped while it
   starts. Only `kill -9` or a crash of the machine leaves it behind.
3. **The password is random and new each time**, 256 bits, and printed on the terminal.
4. **No second factor is demanded.** It would protect data that is gone in an hour, on an
   address that is localhost unless `--try-listen` says otherwise. Sessions still count as
   signed in without one, so policies that ask for a second factor see none.
5. **It cannot be switched on for a real server.** The option does not read a configuration
   file, and a configuration file that names the setting is refused.
6. The console says on every page that everything will be deleted.

In the container images the address is 0.0.0.0, because a published port does not reach
localhost of a container. The documented command publishes the port on localhost.

## Consequences

- There is one more path through sign-in to test: `crates/noglobe-server/tests/trial.rs`.
- Where the temporary directory is in memory (tmpfs), large uploads use memory. `TMPDIR`
  names another place.
