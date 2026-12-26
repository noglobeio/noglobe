# S3 compatibility

The list of operations, headers and deviations is maintained in one place:
[S3 API](../wiki/S3-API.md). What is missing is under
[Limits](../wiki/Limits.md).

Principles:

- What is not implemented is refused with `501 NotImplemented`, never accepted
  and ignored. A client that asks for a KMS key or an ACL must not believe it
  got it.
- Errors have S3's codes, status and XML, because SDKs decide by them whether to
  try again.
- Deviations are deliberate and documented: no anonymous access except
  for reading what was made public ([ADR-025](../adr/ADR-025-sharing.md)), keys without
  U+0000, `AccessDenied` instead of `NoSuchKey` for callers who may not list.

Tested with `crates/noglobe-server/tests/s3.rs` and with the AWS CLI,
boto3, the AWS SDKs for JavaScript and Go, and rclone against a running server. The Ceph `s3-tests` suite has not been run yet.
