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
    put_bytes(e, path, "<script>alert(1)</script>".into(), o).await
}

/// Upload `body`, with its length as browsers send it.
async fn put_bytes(e: &Env, path: &str, body: String, o: Opts) -> Resp {
    use tower::ServiceExt;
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

#[tokio::test]
async fn settings_and_versions_in_the_console() {
    let e = env().await;
    let (cookie, csrf, _) = root_full_session(&e).await;
    let o = with(&cookie, &csrf);
    let send = async |m: &str, p: &str, b: serde_json::Value| {
        let r = call(&e, m, &format!("/v1/buckets{p}"), b, o.clone()).await;
        assert!(r.status.is_success(), "{m} {p}: {:?}", r.json);
        r.json
    };
    let new = json!({"name": "data", "versioning": true, "encryption": true});
    send("POST", "", new).await;
    let b = send("GET", "/data", json!({})).await;
    assert_eq!(b["versioning"], "enabled");
    assert_eq!(
        b["encryption"],
        json!({"enabled": true, "by_server": false})
    );
    assert_eq!(b["object_lock"], json!(null));

    // Bodies are JSON here, so the content is a number.
    for n in 1..=3 {
        send("PUT", "/data/object?key=k&overwrite=true", json!(n)).await;
    }
    send("PUT", "/data/object?key=k2", json!(9)).await;
    let ids = async || {
        let v = send("GET", "/data/versions?key=k", json!({})).await;
        let list = v["versions"].as_array().unwrap().clone();
        list.iter()
            .map(|v| v["id"].as_str().unwrap().to_string())
            .collect::<Vec<_>>()
    };
    let first = ids().await;
    assert_eq!(first.len(), 3, "k2 is another object");
    let change = |id: &str, action: &str| json!({"key": "k", "id": id, "action": action});
    send("POST", "/data/versions", change(&first[2], "restore")).await;
    let current = send("GET", "/data/download?key=k", json!({})).await;
    assert_eq!(current, json!(1));
    let old = format!("/data/download?key=k&version={}", first[1]);
    assert_eq!(send("GET", &old, json!({})).await, json!(2));
    send("POST", "/data/versions", change(&first[1], "delete")).await;
    assert_eq!(ids().await.len(), 3);
    let head = send("GET", "/data/object?key=k", json!({})).await;
    assert_eq!(head["encrypted"], true);
    assert_eq!(head["headers"], json!({}), "the key is not shown");

    // Deleted and brought back.
    send("POST", "/data/delete", json!({"keys": ["k"]})).await;
    let gone = send("GET", "/data/deleted", json!({})).await;
    let entry = &gone["entries"][0];
    assert_eq!(
        (entry["key"].as_str(), &gone["next"]),
        (Some("k"), &json!(null))
    );
    // Only a delete marker can be removed this way.
    let data = json!({"key": "k", "id": first[0]});
    let r = call(&e, "POST", "/v1/buckets/data/undelete", data, o.clone()).await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
    send(
        "POST",
        "/data/undelete",
        json!({"key": "k", "id": entry["id"]}),
    )
    .await;
    assert_eq!(
        send("GET", "/data/download?key=k", json!({})).await,
        json!(1)
    );

    let rule = json!({"id": "r", "enabled": true, "prefix": "a", "larger_than": null, "smaller_than": 5,
        "expire_days": 3, "expire_date": null, "expire_markers": false,
        "noncurrent_days": 2, "noncurrent_keep": 1, "abort_days": null, "tags": {"tmp": "yes"}});
    send("PUT", "/data/lifecycle", json!({"rules": [rule]})).await;
    let have = send("GET", "/data/lifecycle", json!({})).await;
    assert_eq!(have["rules"], json!([rule]));
    let mut bad = rule.clone();
    bad["expire_date"] = json!(0);
    let bad = json!({"rules": [bad]});
    let r = call(&e, "PUT", "/v1/buckets/data/lifecycle", bad, o.clone()).await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);

    let lock = json!({"default": {"mode": "COMPLIANCE", "period": 1, "years": false}});
    send("PUT", "/data/object-lock", lock.clone()).await;
    assert_eq!(send("GET", "/data", json!({})).await["object_lock"], lock);
    send("PUT", "/data/object?key=k&overwrite=true", json!(5)).await;
    let locked = ids().await[0].clone();
    let body = change(&locked, "delete");
    let r = call(&e, "POST", "/v1/buckets/data/versions", body, o.clone()).await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);

    // Another user needs a permission for each of these.
    create_user(&e, "bob", "a long enough password", Some("ReadOnly")).await;
    let r = login(&e, "bob", "a long enough password").await;
    let bob = with(&r.cookie().unwrap(), &r.csrf());
    let b = call(&e, "GET", "/v1/buckets/data", json!({}), bob.clone()).await;
    for right in [
        "write_versioning",
        "write_encryption",
        "write_object_lock",
        "write_lifecycle",
        "delete_versions",
    ] {
        assert_eq!(b.json["can"][right], false, "{right}");
    }
    for (m, p, body) in [
        ("PUT", "versioning", json!({"enabled": false})),
        ("PUT", "encryption", json!({"enabled": false})),
        ("PUT", "object-lock", json!({"default": null})),
        ("PUT", "lifecycle", json!({"rules": []})),
        ("POST", "versions", change(&first[0], "delete")),
        ("POST", "versions", change(&first[0], "restore")),
        ("POST", "undelete", json!({"key": "k", "id": first[0]})),
    ] {
        let p = format!("/v1/buckets/data/{p}");
        let r = call(&e, m, &p, body, bob.clone()).await;
        assert_eq!(r.status, StatusCode::FORBIDDEN, "{m} {p}");
    }
}

#[tokio::test]
async fn the_console_sends_large_files_in_parts() {
    let e = env().await;
    let (cookie, csrf, _) = root_full_session(&e).await;
    let o = with(&cookie, &csrf);
    let at = "/v1/buckets/data/uploads";
    call(
        &e,
        "POST",
        "/v1/buckets",
        json!({"name": "data"}),
        o.clone(),
    )
    .await;
    let bodies = ["x".repeat(5 << 20), "end".to_string()];
    let send = async |overwrite: bool| {
        let new = json!({"key": "a/b", "content_type": "text/x", "overwrite": overwrite});
        let r = call(&e, "POST", at, new, o.clone()).await;
        if r.status != StatusCode::OK {
            return r;
        }
        let id = r.json["id"].as_str().unwrap().to_string();
        let mut parts = Vec::new();
        for (i, b) in bodies.iter().enumerate() {
            let part = i + 1;
            let path = format!("{at}/part?key=a%2Fb&id={id}&part={part}");
            let r = put_bytes(&e, &path, b.clone(), o.clone()).await;
            assert_eq!(r.status, StatusCode::OK, "{:?}", r.json);
            parts.push(json!({"part": part, "etag": r.json["etag"]}));
        }
        let done = json!({"key": "a/b", "id": id, "parts": parts, "overwrite": overwrite});
        call(&e, "POST", &format!("{at}/complete"), done, o.clone()).await
    };
    let r = send(false).await;
    assert_eq!(r.status, StatusCode::OK, "{:?}", r.json);
    assert!(r.json["etag"].as_str().unwrap().ends_with("-2"));
    let head = "/v1/buckets/data/object?key=a%2Fb";
    let r = call(&e, "GET", head, json!({}), o.clone()).await;
    assert_eq!(r.json["size"], json!((5 << 20) + 3), "{:?}", r.json);
    assert_eq!(send(false).await.status, StatusCode::CONFLICT);
    assert_eq!(send(true).await.status, StatusCode::OK);

    // Not with the wrong id or number, and not without the right to write.
    let id = noglobe_core::id::UploadId::generate();
    for (query, status) in [
        (format!("id={id}&part=1"), StatusCode::NOT_FOUND),
        (format!("id={id}&part=10001"), StatusCode::BAD_REQUEST),
        ("id=x&part=1".to_string(), StatusCode::BAD_REQUEST),
    ] {
        let path = format!("{at}/part?key=a%2Fb&{query}");
        let r = put_bytes(&e, &path, "1".into(), o.clone()).await;
        assert_eq!(r.status, status, "{query}");
    }
}
