use thiserror::Error;

/// A domain value failed validation. Messages are safe to return to clients.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum ValidationError {
    #[error("invalid bucket name: {0}")]
    BucketName(&'static str),
    #[error("invalid object key: {0}")]
    ObjectKey(&'static str),
    #[error("invalid manifest: {0}")]
    Manifest(String),
    #[error("invalid durability policy: {0}")]
    Policy(String),
    #[error("invalid bucket setting: {0}")]
    Bucket(String),
    #[error("invalid identifier: {0}")]
    Identifier(String),
}
