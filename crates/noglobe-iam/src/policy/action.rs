//! The action catalogue. Action patterns in policies must match at least one
//! known action, so typos are rejected when a policy is saved.

/// Resource used for `admin:*` actions.
pub const ADMIN_RESOURCE: &str = "arn:noglobe:admin:::cluster";
/// Resource used for `console:Login`.
pub const CONSOLE_RESOURCE: &str = "arn:noglobe:admin:::console";

pub const S3: &[&str] = &[
    "AbortMultipartUpload",
    "BypassGovernanceRetention",
    "CreateBucket",
    "DeleteBucket",
    "DeleteBucketPolicy",
    "DeleteObject",
    "DeleteObjectTagging",
    "DeleteObjectVersion",
    "DeleteObjectVersionTagging",
    "GetBucketCors",
    "GetBucketLocation",
    "GetBucketNotification",
    "GetBucketObjectLockConfiguration",
    "GetBucketPolicy",
    "GetBucketTagging",
    "GetBucketVersioning",
    "GetEncryptionConfiguration",
    "GetLifecycleConfiguration",
    "GetObject",
    "GetObjectAttributes",
    "GetObjectLegalHold",
    "GetObjectRetention",
    "GetObjectTagging",
    "GetObjectVersion",
    "GetObjectVersionTagging",
    "GetReplicationConfiguration",
    "ListAllMyBuckets",
    "ListBucket",
    "ListBucketMultipartUploads",
    "ListBucketVersions",
    "ListMultipartUploadParts",
    "PutBucketCors",
    "PutBucketNotification",
    "PutBucketObjectLockConfiguration",
    "PutBucketPolicy",
    "PutBucketTagging",
    "PutBucketVersioning",
    "PutEncryptionConfiguration",
    "PutLifecycleConfiguration",
    "PutObject",
    "PutObjectAcl",
    "PutObjectLegalHold",
    "PutObjectRetention",
    "PutObjectTagging",
    "PutObjectVersionTagging",
    "PutReplicationConfiguration",
    "ReplicateDelete",
    "ReplicateObject",
];

pub const IAM: &[&str] = &[
    "AddUserToGroup",
    "AttachGroupPolicy",
    "AttachUserPolicy",
    "ChangePassword",
    "CreateAccessKey",
    "CreateGroup",
    "CreatePolicy",
    "CreatePolicyVersion",
    "CreateServiceAccount",
    "CreateUser",
    "DeactivateMFADevice",
    "DeleteAccessKey",
    "DeleteGroup",
    "DeleteGroupPolicy",
    "DeletePolicy",
    "DeleteServiceAccount",
    "DeleteUser",
    "DeleteUserPolicy",
    "DetachGroupPolicy",
    "DetachUserPolicy",
    "EnableMFADevice",
    "GetGroup",
    "GetPolicy",
    "GetUser",
    "ListAccessKeys",
    "ListGroups",
    "ListMFADevices",
    "ListPolicies",
    "ListServiceAccounts",
    "ListUsers",
    "PutGroupPolicy",
    "PutUserPolicy",
    "RemoveUserFromGroup",
    "SetUserPassword",
    "SimulatePolicy",
    "UpdateAccessKey",
    "UpdateUser",
];

pub const ADMIN: &[&str] = &[
    "ConfigureIdentity",
    "ManageConfig",
    "ManageDisks",
    "ManageSessions",
    "ManageTopology",
    "ReadAudit",
    "ReadMetrics",
    "RunJobs",
    "ServerInfo",
];

pub const CONSOLE: &[&str] = &["Login"];

pub const SERVICES: &[(&str, &[&str])] = &[
    ("s3", S3),
    ("iam", IAM),
    ("admin", ADMIN),
    ("console", CONSOLE),
];

/// Every known action, `service:Name`.
pub fn all() -> impl Iterator<Item = String> {
    SERVICES
        .iter()
        .flat_map(|(svc, names)| names.iter().map(move |n| format!("{svc}:{n}")))
}

/// Is `action` (e.g. `s3:GetObject`, any case) a known action?
#[must_use]
pub fn is_known(action: &str) -> bool {
    all().any(|a| a.eq_ignore_ascii_case(action))
}

/// Validate an action pattern from a policy.
pub fn check_pattern(pattern: &str) -> Result<(), String> {
    if pattern == "*" {
        return Ok(());
    }
    let Some((svc, name)) = pattern.split_once(':') else {
        return Err(format!(
            "action {pattern:?} must be \"service:Action\" or \"*\""
        ));
    };
    let Some((_, names)) = SERVICES.iter().find(|(s, _)| s.eq_ignore_ascii_case(svc)) else {
        return Err(format!(
            "unknown action service {svc:?} in {pattern:?} (expected s3, iam, admin or console)"
        ));
    };
    if name.is_empty() || name.contains("${") {
        return Err(format!("invalid action {pattern:?}"));
    }
    if !names
        .iter()
        .any(|n| super::glob::simple_match(name, n, true))
    {
        return Err(format!("action {pattern:?} matches no known action"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn patterns() {
        assert!(check_pattern("*").is_ok());
        assert!(check_pattern("s3:*").is_ok());
        assert!(check_pattern("S3:getobject").is_ok());
        assert!(check_pattern("s3:Get*").is_ok());
        assert!(check_pattern("s3:GetObjct").is_err());
        assert!(check_pattern("ec2:RunInstances").is_err());
        assert!(check_pattern("GetObject").is_err());
        assert!(is_known("iam:CreateUser"));
        assert!(!is_known("iam:CreateUserX"));
    }
}
