//! noglobe identity and access management (console-and-iam.md, ADR-009).
//!
//! Pure library, no IO: the policy language (parse, validate, evaluate,
//! simulate), console password hashing (Argon2id), TOTP MFA (RFC 6238),
//! sealing of secrets under the cluster master key (AES-256-GCM) and random
//! tokens. Persistence lives in the metadata engine; HTTP in the server.

pub mod model;
pub mod password;
pub mod policy;
pub mod secret;
pub mod token;
pub mod totp;
