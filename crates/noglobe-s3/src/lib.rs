//! The S3 protocol, without any I/O: everything here is a pure function or a
//! state machine over bytes, so it can be tested exhaustively.
//!
//! * [`sigv4`]: AWS Signature Version 4 verification (header and presigned).
//! * [`chunked`]: the `aws-chunked` streaming payload decoder.
//! * [`checksum`]: payload checksums (`x-amz-checksum-*`).
//! * [`md5`]: MD5 of several payloads at once.
//! * [`uri`]: percent-encoding, query parsing, path-style addressing.
//! * [`semantics`]: ranges and conditional requests.
//! * [`xml`]: response writer and request documents.
//! * [`tagging`], [`cors`]: tags, and access by web pages.
//! * [`forwarding`]: notifications and replication.
//! * [`error`]: S3 error codes.

pub mod checksum;
pub mod chunked;
pub mod cors;
pub mod error;
pub mod forwarding;
pub mod md5;
pub mod post_policy;
pub mod public_access;
pub mod semantics;
pub mod settings;
pub mod sigv4;
pub mod tagging;
pub mod uri;
pub mod xml;

pub use error::{Code, S3Error};
