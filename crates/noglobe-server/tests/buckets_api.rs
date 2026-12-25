//! Console bucket endpoints: permissions, CSRF and safe downloads.
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

struct Client<'a> {
    e: &'a Env,
    o: Opts,
}

impl Client<'_> {
    async fn get(&self, p: &str) -> Resp {
        call(self.e, "GET", p, json!({}), self.o.clone()).await
    }
    async fn post(&self, p: &str, b: serde_json::Value) -> Resp {
        call(self.e, "POST", p, b, self.o.clone()).await
    }
}

use axum::http::StatusCode;
use common::*;
use serde_json::json;

#[tokio::test]
async fn bucket_endpoints_follow_the_policy() {
    let e = env().await;
    create_user(&e, "bob", "a long enough password", Some("ReadOnly")).await;
    let (cookie, csrf, _) = root_full_session(&e).await;
    let root = Client {
        e: &e,
        o: with(&cookie, &csrf),
    };
    let r = login(&e, "bob", "a long enough password").await;
    let bob = Client {
        e: &e,
        o: with(&r.cookie().unwrap(), &r.csrf()),
    };

    let no_csrf = Opts {
        csrf: None,
        ..root.o.clone()
    };
    for (m, p) in [
        ("POST", "/v1/buckets"),
        ("PUT", "/v1/buckets/data/object?key=a"),
        ("DELETE", "/v1/buckets/data"),
    ] {
        let r = call(&e, m, p, json!({"name": "data"}), no_csrf.clone()).await;
        assert_eq!(r.status, StatusCode::FORBIDDEN, "CSRF: {m} {p}");
    }

    let r = root.post("/v1/buckets", json!({"name": "data"})).await;
    assert_eq!(r.status, StatusCode::CREATED, "{:?}", r.json);
    let r = root.post("/v1/buckets", json!({"name": "data"})).await;
    assert_eq!(r.status, StatusCode::CONFLICT);
    let r = root.post("/v1/buckets", json!({"name": "No_Good"})).await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);

    // Read-only users see the bucket and nothing they cannot do is offered.
    let r = bob.get("/v1/buckets").await;
    assert_eq!(r.json["buckets"][0]["name"], "data");
    assert_eq!(r.json["can_create"], false);
    let r = bob.get("/v1/buckets/data").await;
    assert_eq!(r.json["can"]["upload"], false);
    assert_eq!(r.json["can"]["delete_bucket"], false);
    for (path, body) in [
        ("/v1/buckets", json!({"name": "mine"})),
        ("/v1/buckets/data/delete", json!({"keys": ["a"]})),
    ] {
        let r = bob.post(path, body).await;
        assert_eq!(r.status, StatusCode::FORBIDDEN, "{path}");
    }
    // Security pages are for administrators.
    for p in ["overview", "keys", "sessions"] {
        let r = bob.get(&format!("/v1/security/{p}")).await;
        assert_eq!(r.status, StatusCode::FORBIDDEN, "{p}");
        let r = root.get(&format!("/v1/security/{p}")).await;
        assert_eq!(r.status, StatusCode::OK, "{p}");
        let text = r.json.to_string();
        assert!(
            !text.contains("sealed") && !text.contains("secret"),
            "{text}"
        );
    }
    let r = root.get("/v1/security/overview").await;
    assert_eq!(r.json["users"]["without_mfa"], json!(["bob"]));
    // Bad delete requests are refused as a whole.
    for b in [
        json!({}),
        json!({"prefix": ""}),
        json!({"prefix": "a"}),
        json!({"prefix": "a/", "keys": ["b"]}),
    ] {
        let r = root.post("/v1/buckets/data/delete", b.clone()).await;
        assert_eq!(r.status, StatusCode::BAD_REQUEST, "{b}");
    }
    let r = root.get("/v1/buckets/ghost").await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);

    // Upload, overwrite protection, download headers.
    let put = "/v1/buckets/data/object?key=x%2Fpage.html";
    let up = |o: &str| format!("{put}&overwrite={o}");
    let mut o = root.o.clone();
    o.extra_cookie = None;
    let r = call_len(&e, &up("false"), o.clone()).await;
    assert_eq!(r.status, StatusCode::OK, "{:?}", r.json);
    let r = call_len(&e, &up("false"), o.clone()).await;
    assert_eq!(
        (r.status, &r.json["error"]),
        (StatusCode::CONFLICT, &json!("ObjectExists"))
    );
    let r = call_len(&e, &up("true"), o).await;
    assert_eq!(r.status, StatusCode::OK);
    let r = bob.get("/v1/buckets/data/download?key=x%2Fpage.html").await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(r.headers["content-security-policy"], "sandbox");
    assert_eq!(r.headers["x-content-type-options"], "nosniff");
    assert_eq!(
        r.headers["content-disposition"],
        "attachment; filename*=UTF-8''page.html"
    );
    let r = bob.get("/v1/buckets/data/preview?key=x%2Fpage.html").await;
    assert_eq!(r.headers["content-type"], "text/plain; charset=utf-8");
    assert!(
        r.headers["content-security-policy"]
            .to_str()
            .unwrap()
            .starts_with("sandbox")
    );
    assert_eq!(r.headers["x-frame-options"], "DENY");
    let r = root
        .post("/v1/buckets/data/delete", json!({"prefix": "x/"}))
        .await;
    assert_eq!(r.json, json!({"deleted": 1, "more": false}));
}

/// PUT with a Content-Length, as browsers send it.
async fn call_len(e: &Env, path: &str, o: Opts) -> Resp {
    use tower::ServiceExt;
    let body = "<script>alert(1)</script>";
    let req = axum::http::Request::builder()
        .method("PUT")
        .uri(format!("/_noglobe{path}"))
        .header("host", HOST)
        .header("origin", "http://127.0.0.1:9000")
        .header(
            "cookie",
            format!(
                "{}={}",
                noglobe_server::auth::SESSION_COOKIE,
                o.cookie.unwrap()
            ),
        )
        .header("x-csrf-token", o.csrf.unwrap())
        .header("content-type", "text/html")
        .header("content-length", body.len())
        .body(axum::body::Body::from(body))
        .unwrap();
    let r = noglobe_server::s3::router(e.state.clone())
        .oneshot(req)
        .await
        .unwrap();
    let (status, headers) = (r.status(), r.headers().clone());
    let b = axum::body::to_bytes(r.into_body(), 1 << 20).await.unwrap();
    let json = serde_json::from_slice(&b).unwrap_or(serde_json::Value::Null);
    Resp {
        status,
        headers,
        json,
    }
}

#[tokio::test]
async fn names_may_use_any_alphabet() {
    let e = env().await;
    let (cookie, csrf, _) = root_full_session(&e).await;
    let root = Client {
        e: &e,
        o: with(&cookie, &csrf),
    };
    let pw = "çox uzun və güclü şifrə";
    let user =
        json!({"name": "Şəbnəm.Əliyeva", "password": pw, "policies": ["ReadOnly"], "groups": []});
    let r = root.post("/v1/iam/users", user).await;
    assert_eq!(r.status, StatusCode::CREATED, "{:?}", r.json);
    let r = root
        .post("/v1/iam/groups", json!({"name": "mühasibat"}))
        .await;
    assert_eq!(r.status, StatusCode::CREATED);
    let r = root
        .post(
            "/v1/iam/groups/m%C3%BChasibat/members",
            json!({"user": "Şəbnəm.Əliyeva"}),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{:?}", r.json);
    // Typed on a keyboard that composes letters differently.
    let r = login(&e, "S\u{327}əbnəm.Əliyeva", pw).await;
    assert_eq!(
        (r.status, &r.json["user"]),
        (StatusCode::OK, &json!("Şəbnəm.Əliyeva"))
    );
    // A look-alike of an existing name cannot be created.
    for bad in ["r\u{43e}\u{43e}t", "a b", "a\u{202e}b"] {
        let r = root
            .post(
                "/v1/iam/users",
                json!({"name": bad, "policies": [], "groups": []}),
            )
            .await;
        assert_eq!(r.status, StatusCode::BAD_REQUEST, "{bad:?}");
    }
    // Bucket policies can name such a user.
    root.post("/v1/buckets", json!({"name": "data"})).await;
    let doc = r#"{"Version":"2012-10-17","Statement":[{"Effect":"Deny","Principal":{"AWS":"arn:noglobe:iam:::user/Şəbnəm.Əliyeva"},"Action":"s3:ListBucket","Resource":"arn:noglobe:s3:::data"}]}"#;
    let o = root.o.clone();
    let r = call(
        &e,
        "PUT",
        "/v1/buckets/data/policy",
        json!({"document": doc}),
        o,
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{:?}", r.json);
    let r = login(&e, "Şəbnəm.Əliyeva", pw).await;
    let o = with(&r.cookie().unwrap(), &r.csrf());
    let r = call(&e, "GET", "/v1/buckets/data", json!({}), o).await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
}
