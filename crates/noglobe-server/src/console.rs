//! Serves the embedded web console (ADR-013) under `/_noglobe/console/`.

use axum::extract::Path;
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Redirect, Response};

use crate::auth::with_headers;

const NOT_BUILT: &str = "<!doctype html><html lang=\"en\"><head><meta charset=\"utf-8\"><title>noglobe console</title></head>\
<body><h1>Console not built</h1><p>This noglobed binary was compiled without the web console. Build it with \
<code>npm --prefix crates/noglobe-console/web ci &amp;&amp; npm --prefix crates/noglobe-console/web run build</code> \
and rebuild noglobed. The API under <code>/_noglobe/v1/</code> works without it.</p></body></html>";

pub async fn redirect() -> Redirect {
    Redirect::permanent(noglobe_console::BASE_PATH)
}

pub async fn serve_root() -> Response {
    respond("")
}

pub async fn serve(Path(path): Path<String>) -> Response {
    respond(&path)
}

fn respond(path: &str) -> Response {
    if !noglobe_console::is_built() {
        return with_headers(
            (
                StatusCode::SERVICE_UNAVAILABLE,
                [(header::CONTENT_TYPE, "text/html; charset=utf-8")],
                NOT_BUILT,
            )
                .into_response(),
        );
    }
    let Some(asset) = noglobe_console::lookup(path) else {
        return with_headers((StatusCode::NOT_FOUND, "not found\n").into_response());
    };
    let mut r =
        with_headers(([(header::CONTENT_TYPE, asset.content_type)], asset.bytes).into_response());
    if asset.immutable {
        r.headers_mut().insert(
            header::CACHE_CONTROL,
            HeaderValue::from_static("public, max-age=31536000, immutable"),
        );
    }
    r
}
