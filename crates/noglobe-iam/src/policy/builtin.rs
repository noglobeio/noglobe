//! Built-in managed policies (read-only, console-and-iam.md §3).

pub const READ_ONLY: &str = r#"{"Version":"2012-10-17","Statement":[{"Sid":"ReadOnly","Effect":"Allow","Action":["s3:GetObject","s3:GetObjectVersion","s3:GetObjectAttributes","s3:GetObjectTagging","s3:ListBucket","s3:ListBucketVersions","s3:ListAllMyBuckets","s3:GetBucketLocation"],"Resource":"arn:noglobe:s3:::*"},{"Sid":"Console","Effect":"Allow","Action":"console:Login","Resource":"*"}]}"#;

pub const READ_WRITE: &str = r#"{"Version":"2012-10-17","Statement":[{"Sid":"ReadWrite","Effect":"Allow","Action":"s3:*","Resource":"arn:noglobe:s3:::*"},{"Sid":"Console","Effect":"Allow","Action":"console:Login","Resource":"*"}]}"#;

pub const WRITE_ONLY: &str = r#"{"Version":"2012-10-17","Statement":[{"Sid":"WriteOnly","Effect":"Allow","Action":["s3:PutObject","s3:AbortMultipartUpload","s3:ListMultipartUploadParts"],"Resource":"arn:noglobe:s3:::*"}]}"#;

pub const CONSOLE_ADMIN: &str = r#"{"Version":"2012-10-17","Statement":[{"Sid":"Everything","Effect":"Allow","Action":["s3:*","iam:*","admin:*","console:*"],"Resource":"*"}]}"#;

pub const IAM_ADMIN: &str = r#"{"Version":"2012-10-17","Statement":[{"Sid":"Iam","Effect":"Allow","Action":"iam:*","Resource":"arn:noglobe:iam:::*"},{"Sid":"Console","Effect":"Allow","Action":"console:Login","Resource":"*"}]}"#;

pub const DIAGNOSTICS: &str = r#"{"Version":"2012-10-17","Statement":[{"Sid":"Diagnostics","Effect":"Allow","Action":["admin:ServerInfo","admin:ReadMetrics","admin:ReadAudit"],"Resource":"*"},{"Sid":"Console","Effect":"Allow","Action":"console:Login","Resource":"*"}]}"#;

/// Everything about storage, nothing about people.
pub const STORAGE_ADMIN: &str = r#"{"Version":"2012-10-17","Statement":[{"Sid":"Storage","Effect":"Allow","Action":["s3:*","admin:ServerInfo","admin:ReadMetrics","admin:ManageConfig","admin:ManageDisks"],"Resource":"*"},{"Sid":"Console","Effect":"Allow","Action":"console:Login","Resource":"*"}]}"#;

/// Sees users, policies, keys and the state of the deployment, changes nothing
/// and reads no objects.
pub const SECURITY_AUDIT: &str = r#"{"Version":"2012-10-17","Statement":[{"Sid":"Audit","Effect":"Allow","Action":["iam:Get*","iam:List*","iam:SimulatePolicy","admin:ServerInfo","admin:ReadMetrics","admin:ReadAudit"],"Resource":"*"},{"Sid":"Console","Effect":"Allow","Action":"console:Login","Resource":"*"}]}"#;

/// `(name, document)` for every built-in policy.
pub const ALL: &[(&str, &str)] = &[
    ("ReadOnly", READ_ONLY),
    ("ReadWrite", READ_WRITE),
    ("WriteOnly", WRITE_ONLY),
    ("ConsoleAdmin", CONSOLE_ADMIN),
    ("IamAdmin", IAM_ADMIN),
    ("StorageAdmin", STORAGE_ADMIN),
    ("SecurityAudit", SECURITY_AUDIT),
    ("Diagnostics", DIAGNOSTICS),
];
