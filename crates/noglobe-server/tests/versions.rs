//! Versioning, object lock and lifecycle rules through the S3 API.
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use axum::http::StatusCode;
use common::client::*;
use common::*;
use noglobe_iam::model::Target;
use noglobe_meta::iam::IamCommand;
use noglobe_s3::settings::parse_time;
use noglobe_s3::xml::timestamp;
use noglobe_server::{lifecycle, maintenance};

const DAY: i64 = 24 * 3600;
const ON: &str = "<VersioningConfiguration><Status>Enabled</Status></VersioningConfiguration>";
const OFF: &str = "<VersioningConfiguration><Status>Suspended</Status></VersioningConfiguration>";

async fn versioned(e: &Env) -> Client {
    let c = key(&e.state, "root", None).await;
    c.put("/bkt", b"").await;
    c.put("/bkt?versioning", ON.as_bytes()).await;
    c
}

async fn put(c: &Client, path: &str, body: &[u8]) -> String {
    c.put(path, body).await.h("x-amz-version-id").to_string()
}

/// `(element, key, version id, is latest)` of a version listing.
fn listed(r: &R) -> Vec<(String, String, String, bool)> {
    let text = r.text();
    let mut out = Vec::new();
    for chunk in text.split("<Owner>") {
        for kind in ["Version", "DeleteMarker"] {
            if let Some((_, rest)) = chunk.split_once(&format!("<{kind}>")) {
                let tag = |n: &str| {
                    let (_, v) = rest.split_once(&format!("<{n}>")).unwrap();
                    v.split_once("</").unwrap().0.to_string()
                };
                let latest = tag("IsLatest") == "true";
                out.push((kind.to_string(), tag("Key"), tag("VersionId"), latest));
            }
        }
    }
    out
}

/// A user whose only policy allows `actions` everywhere.
async fn user(e: &Env, name: &str, actions: &str) -> Client {
    create_user(e, name, "a long enough password", None).await;
    let policy = format!("{name}-policy");
    let put = IamCommand::PutPolicy {
        name: policy.clone(),
        document: format!(
            r#"{{"Version":"2012-10-17","Statement":[{{"Effect":"Allow","Action":[{actions}],"Resource":"*"}}]}}"#
        ),
        at: e.state.clock.now(),
    };
    meta_iam(e, put).await;
    let target = Target::User(name.into());
    meta_iam(e, IamCommand::AttachPolicy { target, policy }).await;
    key(&e.state, name, None).await
}

#[tokio::test]
async fn versions_can_be_read_listed_and_deleted() {
    let e = env().await;
    let c = key(&e.state, "root", None).await;
    c.put("/bkt", b"").await;
    assert_eq!(c.get("/bkt?versioning").await.tag("Status"), "");
    let r = c.put("/bkt/k", b"zero").await;
    assert_eq!(r.h("x-amz-version-id"), "", "no versioning, no id");
    c.put("/bkt?versioning", ON.as_bytes()).await;
    assert_eq!(c.get("/bkt?versioning").await.tag("Status"), "Enabled");

    let big = vec![7u8; 3_000_000];
    let v1 = put(&c, "/bkt/k", b"one").await;
    let v2 = put(&c, "/bkt/k", &big).await;
    let r = c.get("/bkt/k").await;
    assert_eq!((r.h("x-amz-version-id"), &r.body), (&*v2, &big));
    for (id, want) in [
        ("null", b"zero".to_vec()),
        (&v1, b"one".to_vec()),
        (&v2, big),
    ] {
        let r = c.get(&format!("/bkt/k?versionId={id}")).await;
        assert_eq!((r.status, r.h("x-amz-version-id")), (StatusCode::OK, id));
        assert_eq!(r.body, want);
    }
    let missing = "01a00000-0000-7000-8000-000000000000";
    let r = c.get(&format!("/bkt/k?versionId={missing}")).await;
    assert_eq!(
        (r.status, r.code().as_str()),
        (StatusCode::NOT_FOUND, "NoSuchVersion")
    );
    assert_eq!(c.get("/bkt/k?versionId=7").await.code(), "InvalidArgument");

    // Deleting hides the object behind a marker.
    let r = c.send("DELETE", "/bkt/k", &[], b"").await;
    let marker = r.h("x-amz-version-id").to_string();
    assert_eq!(
        (r.status, r.h("x-amz-delete-marker")),
        (StatusCode::NO_CONTENT, "true")
    );
    let r = c.get("/bkt/k").await;
    assert_eq!(
        (r.code().as_str(), r.h("x-amz-delete-marker")),
        ("NoSuchKey", "true")
    );
    let r = c.get(&format!("/bkt/k?versionId={marker}")).await;
    assert_eq!(r.status, StatusCode::METHOD_NOT_ALLOWED);
    assert!(
        !c.get("/bkt?list-type=2")
            .await
            .text()
            .contains("<Contents>")
    );

    // Pages of one: every entry once, newest first.
    let (mut all, mut next) = (Vec::new(), String::new());
    loop {
        let r = c.get(&format!("/bkt?versions&max-keys=1{next}")).await;
        all.extend(listed(&r));
        if r.tag("IsTruncated") != "true" {
            break;
        }
        let (k, v) = (r.tag("NextKeyMarker"), r.tag("NextVersionIdMarker"));
        next = format!("&key-marker={k}&version-id-marker={v}");
    }
    let ids: Vec<_> = all.iter().map(|v| (&*v.0, &*v.2)).collect();
    let want = [
        ("DeleteMarker", &*marker),
        ("Version", &*v2),
        ("Version", &*v1),
        ("Version", "null"),
    ];
    assert_eq!(ids, want);
    // The id of a version works as a marker as well.
    let next = format!("/bkt?versions&key-marker=k&version-id-marker={v2}");
    assert_eq!(listed(&c.get(&next).await).len(), 2);

    // An old version is restored by copying it.
    let from = format!("/bkt/k?versionId={v1}");
    let r = c
        .send("PUT", "/bkt/k", &[("x-amz-copy-source", &from)], b"")
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert_eq!(r.h("x-amz-copy-source-version-id"), v1);
    assert_eq!(c.get("/bkt/k").await.body, b"one");
    let restored = r.h("x-amz-version-id").to_string();

    // Many at once, by version; one marker, one unknown id.
    let doc = format!(
        "<Delete><Object><Key>k</Key><VersionId>{restored}</VersionId></Object>\
         <Object><Key>k</Key><VersionId>{marker}</VersionId></Object>\
         <Object><Key>k</Key><VersionId>junk</VersionId></Object><Object><Key>new</Key></Object></Delete>"
    );
    let r = c
        .send("POST", "/bkt?delete", &[], doc.as_bytes())
        .await
        .text();
    assert_eq!(r.matches("<Deleted>").count(), 3, "{r}");
    assert_eq!(r.matches("<DeleteMarker>true").count(), 2, "{r}");
    assert_eq!(r.matches("<Error>").count(), 1, "{r}");
    assert_eq!(c.get("/bkt/k").await.h("x-amz-version-id"), v2);
}

#[tokio::test]
async fn suspending_keeps_versions() {
    let e = env().await;
    let c = versioned(&e).await;
    let v1 = put(&c, "/bkt/k", b"one").await;
    c.put("/bkt?versioning", OFF.as_bytes()).await;
    assert_eq!(put(&c, "/bkt/k", b"two").await, "null");
    assert_eq!(put(&c, "/bkt/k", b"three").await, "null");
    assert_eq!(listed(&c.get("/bkt?versions").await).len(), 2);
    let r = c.send("DELETE", "/bkt/k?versionId=null", &[], b"").await;
    assert_eq!(r.status, StatusCode::NO_CONTENT);
    assert_eq!(c.get("/bkt/k").await.h("x-amz-version-id"), v1);
}

#[tokio::test]
async fn multipart_uploads_become_versions() {
    let e = env().await;
    let c = versioned(&e).await;
    let first = put(&c, "/bkt/k", b"one").await;
    let id = c
        .send("POST", "/bkt/k?uploads", &[], b"")
        .await
        .tag("UploadId");
    let part = c
        .put(&format!("/bkt/k?uploadId={id}&partNumber=1"), b"part")
        .await;
    assert_eq!(part.h("x-amz-version-id"), "");
    let doc = format!(
        "<CompleteMultipartUpload><Part><PartNumber>1</PartNumber><ETag>{}</ETag></Part></CompleteMultipartUpload>",
        part.h("etag")
    );
    let path = format!("/bkt/k?uploadId={id}");
    let done = c.send("POST", &path, &[], doc.as_bytes()).await;
    let v = done.h("x-amz-version-id").to_string();
    assert!(!v.is_empty() && v != first);
    // A repetition finds the same version, even if it is no longer current.
    put(&c, "/bkt/k", b"three").await;
    let again = c.send("POST", &path, &[], doc.as_bytes()).await;
    assert_eq!(again.h("x-amz-version-id"), v, "{}", again.text());
    assert_eq!(listed(&c.get("/bkt?versions").await).len(), 3);
}

#[tokio::test]
async fn old_versions_need_their_own_permission() {
    let e = env().await;
    let c = versioned(&e).await;
    let v1 = put(&c, "/bkt/k", b"one").await;
    let plain = user(
        &e,
        "plain",
        r#""s3:GetObject","s3:DeleteObject","s3:ListBucket""#,
    )
    .await;
    let path = format!("/bkt/k?versionId={v1}");
    assert_eq!(plain.get("/bkt/k").await.status, StatusCode::OK);
    for r in [
        plain.get(&path).await,
        plain.send("DELETE", &path, &[], b"").await,
        plain.get("/bkt?versions").await,
        plain.get("/bkt?lifecycle").await,
        plain
            .send("PUT", "/bkt?versioning", &[], OFF.as_bytes())
            .await,
    ] {
        assert_eq!(
            (r.status, r.code().as_str()),
            (StatusCode::FORBIDDEN, "AccessDenied")
        );
    }
    let doc = format!("<Delete><Object><Key>k</Key><VersionId>{v1}</VersionId></Object></Delete>");
    let r = plain.send("POST", "/bkt?delete", &[], doc.as_bytes()).await;
    assert!(r.text().contains("AccessDenied"));
    // What it may do is recoverable.
    plain.send("DELETE", "/bkt/k", &[], b"").await;
    assert_eq!(c.get(&path).await.body, b"one");
}

#[tokio::test]
async fn locked_objects_outlive_everybody() {
    let e = env().await;
    let c = key(&e.state, "root", None).await;
    let lock = [("x-amz-bucket-object-lock-enabled", "true")];
    let r = c.send("PUT", "/safe", &lock, b"").await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert_eq!(c.get("/safe?versioning").await.tag("Status"), "Enabled");
    assert_eq!(
        c.get("/safe?object-lock").await.tag("ObjectLockEnabled"),
        "Enabled"
    );
    let r = c.send("PUT", "/safe?versioning", &[], OFF.as_bytes()).await;
    assert_eq!(
        (r.status, r.code().as_str()),
        (StatusCode::CONFLICT, "InvalidBucketState")
    );

    let until = timestamp((e.state.clock.now().0 / 1_000_000_000 + 10 * DAY) * 1_000_000_000);
    let compliance = [
        ("x-amz-object-lock-mode", "COMPLIANCE"),
        ("x-amz-object-lock-retain-until-date", &*until),
    ];
    for (i, body) in [b"small".to_vec(), vec![1; 2_000_000]].iter().enumerate() {
        let path = format!("/safe/k{i}");
        let r = c.send("PUT", &path, &compliance, body).await;
        assert_eq!(r.status, StatusCode::OK, "{}", r.text());
        let path = format!("{path}?versionId={}", r.h("x-amz-version-id"));
        let r = c.send("HEAD", &path, &[], b"").await;
        assert_eq!(r.h("x-amz-object-lock-mode"), "COMPLIANCE");
        assert_eq!(r.h("x-amz-object-lock-retain-until-date"), until);
        let bypass = [("x-amz-bypass-governance-retention", "true")];
        for h in [&[][..], &bypass] {
            let r = c.send("DELETE", &path, h, b"").await;
            assert_eq!(
                (r.status, r.code().as_str()),
                (StatusCode::FORBIDDEN, "AccessDenied")
            );
        }
    }
    let v = put(&c, "/safe/k", b"x").await;
    let at = |q: &str| format!("/safe/k?{q}&versionId={v}");
    let none = c.get(&at("retention")).await;
    assert_eq!(none.code(), "NoSuchObjectLockConfiguration");
    // Legal hold, until it is lifted.
    c.put(
        &at("legal-hold"),
        b"<LegalHold><Status>ON</Status></LegalHold>",
    )
    .await;
    assert_eq!(c.get(&at("legal-hold")).await.tag("Status"), "ON");
    let gone = c.send("DELETE", &at("x-id=DeleteObject"), &[], b"").await;
    assert_eq!(gone.status, StatusCode::FORBIDDEN);
    c.put(
        &at("legal-hold"),
        b"<LegalHold><Status>OFF</Status></LegalHold>",
    )
    .await;
    // Governance yields to those who may bypass it and say so.
    let doc = format!(
        "<Retention><Mode>GOVERNANCE</Mode><RetainUntilDate>{until}</RetainUntilDate></Retention>"
    );
    c.put(&at("retention"), doc.as_bytes()).await;
    assert_eq!(c.get(&at("retention")).await.tag("RetainUntilDate"), until);
    let clerk = user(
        &e,
        "clerk",
        r#""s3:DeleteObjectVersion","s3:PutObjectRetention""#,
    )
    .await;
    let bypass = [("x-amz-bypass-governance-retention", "true")];
    for h in [&[][..], &bypass] {
        let r = clerk.send("DELETE", &at("x-id=DeleteObject"), h, b"").await;
        assert_eq!(r.status, StatusCode::FORBIDDEN);
        let r = clerk
            .send("PUT", &at("retention"), h, b"<Retention/>")
            .await;
        assert_eq!(r.status, StatusCode::FORBIDDEN);
    }
    let r = c
        .send("DELETE", &at("x-id=DeleteObject"), &bypass, b"")
        .await;
    assert_eq!(r.status, StatusCode::NO_CONTENT);

    // Defaults apply to what comes without settings.
    let doc = "<ObjectLockConfiguration><ObjectLockEnabled>Enabled</ObjectLockEnabled><Rule><DefaultRetention>\
               <Mode>GOVERNANCE</Mode><Days>3</Days></DefaultRetention></Rule></ObjectLockConfiguration>";
    c.put("/safe?object-lock", doc.as_bytes()).await;
    assert_eq!(c.get("/safe?object-lock").await.tag("Days"), "3");
    put(&c, "/safe/d", b"x").await;
    let have = parse_time(&c.get("/safe/d?retention").await.tag("RetainUntilDate")).unwrap();
    let days = (have.0 - e.state.clock.now().0) / 1_000_000_000;
    assert!((3 * DAY - 60..=3 * DAY).contains(&days));

    // Refused where it could not be honoured, also for multipart uploads.
    c.put("/bkt", b"").await;
    for (m, p) in [("PUT", "/bkt/k"), ("POST", "/bkt/k?uploads")] {
        let r = c.send(m, p, &compliance, b"").await;
        assert_eq!(r.code(), "InvalidRequest", "{m}");
    }
    let half = [compliance[0]];
    assert_eq!(
        c.send("PUT", "/safe/h", &half, b"").await.code(),
        "InvalidArgument"
    );
    let past = [
        compliance[0],
        (
            "x-amz-object-lock-retain-until-date",
            "2020-01-01T00:00:00Z",
        ),
    ];
    assert_eq!(
        c.send("PUT", "/safe/h", &past, b"").await.code(),
        "InvalidArgument"
    );
    let r = c.get("/bkt?object-lock").await;
    assert_eq!(r.code(), "ObjectLockConfigurationNotFoundError");
}

#[tokio::test]
async fn rules_expire_what_they_should() {
    let e = env().await;
    let c = versioned(&e).await;
    c.put("/plain", b"").await;
    let missing = c.get("/bkt?lifecycle").await;
    assert_eq!(missing.code(), "NoSuchLifecycleConfiguration");
    let rules = "<LifecycleConfiguration>\
        <Rule><ID>logs</ID><Filter><Prefix>logs/</Prefix></Filter><Status>Enabled</Status>\
        <Expiration><Days>5</Days></Expiration></Rule>\
        <Rule><ID>old</ID><Filter/><Status>Enabled</Status><NoncurrentVersionExpiration>\
        <NoncurrentDays>2</NoncurrentDays><NewerNoncurrentVersions>1</NewerNoncurrentVersions></NoncurrentVersionExpiration>\
        <AbortIncompleteMultipartUpload><DaysAfterInitiation>1</DaysAfterInitiation></AbortIncompleteMultipartUpload></Rule>\
        <Rule><ID>off</ID><Filter/><Status>Disabled</Status><Expiration><Days>1</Days></Expiration></Rule>\
        </LifecycleConfiguration>";
    for b in ["bkt", "plain"] {
        c.put(&format!("/{b}?lifecycle"), rules.as_bytes()).await;
        c.put(&format!("/{b}/logs/a"), b"log").await;
        c.put(&format!("/{b}/data"), &vec![1; 100_000]).await;
    }
    assert_eq!(
        c.get("/bkt?lifecycle")
            .await
            .text()
            .matches("<Rule>")
            .count(),
        3
    );
    let mut ids = vec![];
    for i in 0..4 {
        ids.push(put(&c, "/bkt/data", format!("v{i}").as_bytes()).await);
    }
    let upload = c.send("POST", "/bkt/up?uploads", &[], b"").await;
    assert_eq!(upload.status, StatusCode::OK);

    let run = async || lifecycle::run_once(&e.state).await.unwrap();
    let nothing = lifecycle::Report::default();
    assert_eq!(run().await, nothing, "nothing is old enough");
    e.state.clock.advance_secs(3 * DAY);
    let r = run().await;
    // Five versions of `data`: the current one and one more stay.
    assert_eq!((r.versions, r.uploads), (3, 1));
    let left = listed(&c.get("/bkt?versions&prefix=data").await);
    let left: Vec<_> = left.iter().map(|v| &v.2).collect();
    assert_eq!(left, [&ids[3], &ids[2]]);
    assert_eq!(run().await, nothing);

    e.state.clock.advance_secs(3 * DAY);
    assert_eq!(run().await.versions, 2, "logs/a in both buckets");
    for b in ["bkt", "plain"] {
        assert_eq!(c.get(&format!("/{b}/logs/a")).await.code(), "NoSuchKey");
        assert_eq!(c.get(&format!("/{b}/data")).await.status, StatusCode::OK);
    }
    // In the versioned bucket it is only hidden, for now; `keep` protects it.
    let kinds = |r: R| listed(&r).into_iter().map(|v| v.0).collect::<Vec<_>>();
    let have = kinds(c.get("/bkt?versions&prefix=logs").await);
    assert_eq!(have, ["DeleteMarker", "Version"]);

    // Without versions behind it, a delete marker goes too.
    let v = listed(&c.get("/bkt?versions&prefix=logs").await)[1]
        .2
        .clone();
    c.send("DELETE", &format!("/bkt/logs/a?versionId={v}"), &[], b"")
        .await;
    e.state.clock.advance_secs(6 * DAY);
    assert_eq!(run().await.versions, 1);
    assert!(listed(&c.get("/bkt?versions&prefix=logs").await).is_empty());

    // The space comes back.
    e.state.clock.advance_secs(2 * DAY);
    let r = maintenance::run_once(&e.state).await.unwrap();
    assert_eq!(r.deleted_chunks, 1);
    assert_eq!(c.get("/plain/data").await.body.len(), 100_000);

    let r = c.send("DELETE", "/bkt?lifecycle", &[], b"").await;
    assert_eq!(r.status, StatusCode::NO_CONTENT);
    assert_eq!(c.get("/bkt?lifecycle").await.status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn expiry_respects_locks() {
    let e = env().await;
    let c = key(&e.state, "root", None).await;
    let lock = [("x-amz-bucket-object-lock-enabled", "true")];
    c.send("PUT", "/safe", &lock, b"").await;
    let rules = "<LifecycleConfiguration><Rule><Filter/><Status>Enabled</Status>\
        <NoncurrentVersionExpiration><NoncurrentDays>1</NoncurrentDays></NoncurrentVersionExpiration>\
        </Rule></LifecycleConfiguration>";
    c.put("/safe?lifecycle", rules.as_bytes()).await;
    let v = put(&c, "/safe/k", b"one").await;
    let hold = format!("/safe/k?legal-hold&versionId={v}");
    c.put(&hold, b"<LegalHold><Status>ON</Status></LegalHold>")
        .await;
    put(&c, "/safe/k", b"two").await;
    e.state.clock.advance_secs(5 * DAY);
    assert_eq!(lifecycle::run_once(&e.state).await.unwrap().versions, 0);
    c.put(&hold, b"<LegalHold><Status>OFF</Status></LegalHold>")
        .await;
    assert_eq!(lifecycle::run_once(&e.state).await.unwrap().versions, 1);
}
