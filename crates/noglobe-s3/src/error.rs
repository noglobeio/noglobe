//! S3 error codes.

/// An S3 failure: a protocol code and a message safe to show to the client.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{code:?}: {message}")]
pub struct S3Error {
    pub code: Code,
    pub message: String,
    /// Response headers that belong to the failure.
    pub headers: Vec<(&'static str, String)>,
}

impl S3Error {
    pub fn new(code: Code, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            headers: Vec::new(),
        }
    }

    #[must_use]
    pub fn with(mut self, header: &'static str, value: impl Into<String>) -> Self {
        self.headers.push((header, value.into()));
        self
    }
}

impl From<Code> for S3Error {
    fn from(code: Code) -> Self {
        Self::new(code, code.message())
    }
}

macro_rules! codes {
    ($($name:ident $status:literal $msg:literal;)*) => {
        #[derive(Debug, Clone, Copy, PartialEq, Eq)]
        pub enum Code { $($name),* }

        impl Code {
            /// The code as it appears in the error document.
            #[must_use]
            pub const fn as_str(self) -> &'static str {
                match self { $(Self::$name => stringify!($name)),* }
            }
            #[must_use]
            pub const fn status(self) -> u16 {
                match self { $(Self::$name => $status),* }
            }
            #[must_use]
            pub const fn message(self) -> &'static str {
                match self { $(Self::$name => $msg),* }
            }
        }
    };
}

codes! {
    AccessDenied 403 "Access Denied";
    AuthorizationHeaderMalformed 400 "The authorization header is malformed";
    AuthorizationQueryParametersError 400 "The presigned URL parameters are malformed";
    BadDigest 400 "The checksum you specified did not match what we received";
    BucketAlreadyOwnedByYou 409 "The bucket already exists";
    BucketNotEmpty 409 "The bucket you tried to delete is not empty";
    EntityTooLarge 400 "Your proposed upload exceeds the maximum allowed size";
    EntityTooSmall 400 "A part other than the last one is smaller than 5 MiB";
    ExpiredToken 400 "The provided access key has expired";
    IncompleteBody 400 "You did not provide the number of bytes specified by the Content-Length header";
    InsufficientStorage 507 "The server has no space left for new data";
    InternalError 500 "We encountered an internal error. Please try again.";
    InvalidAccessKeyId 403 "The access key ID you provided does not exist in our records";
    InvalidArgument 400 "Invalid argument";
    InvalidBucketName 400 "The specified bucket is not valid";
    InvalidBucketState 409 "The request is not valid with the current state of the bucket";
    InvalidDigest 400 "The Content-MD5 or checksum value you specified is not valid";
    InvalidLocationConstraint 400 "The specified location constraint is not valid";
    InvalidPart 400 "One or more of the specified parts could not be found or its ETag does not match";
    InvalidPartOrder 400 "The list of parts was not in ascending order";
    InvalidRange 416 "The requested range is not satisfiable";
    InvalidRequest 400 "Invalid request";
    InvalidURI 400 "Could not parse the specified URI";
    KeyTooLongError 400 "Your key is too long";
    MalformedPolicy 400 "The policy is not valid";
    MalformedXML 400 "The XML you provided was not well-formed or did not validate";
    MalformedPOSTRequest 400 "The body of your POST request is not well-formed multipart/form-data";
    MetadataTooLarge 400 "Your metadata headers exceed the maximum allowed metadata size";
    MethodNotAllowed 405 "The specified method is not allowed against this resource";
    MissingContentLength 411 "You must provide the Content-Length HTTP header";
    NoSuchBucket 404 "The specified bucket does not exist";
    NoSuchBucketPolicy 404 "The bucket policy does not exist";
    NoSuchCORSConfiguration 404 "The bucket has no CORS configuration";
    NoSuchTagSet 404 "The bucket has no tags";
    ReplicationConfigurationNotFoundError 404 "The bucket is not replicated";
    InvalidTag 400 "The tags are not valid";
    NoSuchKey 404 "The specified key does not exist";
    NoSuchLifecycleConfiguration 404 "The lifecycle configuration does not exist";
    NoSuchObjectLockConfiguration 404 "The specified object does not have an object lock configuration";
    NoSuchPublicAccessBlockConfiguration 404 "The public access block configuration was not found";
    NoSuchUpload 404 "The specified multipart upload does not exist";
    NoSuchVersion 404 "The specified version does not exist";
    NotImplemented 501 "A header or operation you provided implies functionality that is not implemented";
    NotModified 304 "Not Modified";
    ObjectLockConfigurationNotFoundError 404 "Object lock is not enabled for this bucket";
    PreconditionFailed 412 "At least one of the preconditions you specified did not hold";
    RequestTimeTooSkewed 403 "The difference between the request time and the server's time is too large";
    RequestTimeout 400 "The connection was idle for too long";
    ServerSideEncryptionConfigurationNotFoundError 404 "The server side encryption configuration was not found";
    SignatureDoesNotMatch 403 "The request signature we calculated does not match the signature you provided";
    SlowDown 503 "Please reduce your request rate";
    XAmzContentSHA256Mismatch 400 "The provided x-amz-content-sha256 does not match what was computed";
}
