use crate::log;
use crate::store::Store;
use axum::Router;
use axum::extract::{Query, Request, State};
use axum::http::{HeaderValue, StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::{Html, IntoResponse, Json, Response};
use axum::routing::{get, post};
use serde::Deserialize;
use serde_json::json;

const INDEX: &str = include_str!("admin.html");
const CSS: &str = include_str!("admin.css");
const JS: &str = include_str!("admin.js");

pub fn router(store: Store) -> Router {
    Router::new()
        .route("/", get(|| async { Html(INDEX) }))
        .route(
            "/admin.css",
            get(|| async { ([(header::CONTENT_TYPE, "text/css")], CSS) }),
        )
        .route(
            "/admin.js",
            get(|| async { ([(header::CONTENT_TYPE, "text/javascript")], JS) }),
        )
        .route("/api/buckets", get(buckets))
        .route("/api/files", get(files))
        .route("/api/expiry", post(set_expiry))
        .route("/file", get(file))
        .layer(middleware::from_fn(same_origin))
        .with_state(store)
}

/// Only same-origin (or user-initiated, i.e. "none") requests are allowed.
async fn same_origin(req: Request, next: Next) -> Response {
    match req
        .headers()
        .get("sec-fetch-site")
        .and_then(|v| v.to_str().ok())
    {
        Some("same-origin" | "none") => next.run(req).await,
        _ => (
            StatusCode::FORBIDDEN,
            "Sec-Fetch-Site must be same-origin or none\n",
        )
            .into_response(),
    }
}

fn internal(e: redis::RedisError) -> Response {
    log!("Redis error: {e}");
    StatusCode::INTERNAL_SERVER_ERROR.into_response()
}

#[derive(Deserialize)]
struct BucketQ {
    bucket: String,
}

#[derive(Deserialize)]
struct FileQ {
    bucket: String,
    path: String,
}

async fn buckets(State(s): State<Store>) -> Response {
    match s.buckets().await {
        Ok(b) => Json(b).into_response(),
        Err(e) => internal(e),
    }
}

async fn files(State(s): State<Store>, Query(q): Query<BucketQ>) -> Response {
    match s.list(&q.bucket).await {
        Ok(f) => Json(
            f.into_iter()
                .map(|(path, m, exp)| {
                    json!({
                        "path": path,
                        "size": m.size,
                        "content_type": m.content_type,
                        "modified": m.modified,
                        "expires_at": exp,
                    })
                })
                .collect::<Vec<_>>(),
        )
        .into_response(),
        Err(e) => internal(e),
    }
}

async fn file(State(s): State<Store>, Query(q): Query<FileQ>) -> Response {
    match s.get(&q.bucket, &q.path).await {
        Ok(Some((m, body))) => {
            let ct = HeaderValue::from_str(&m.content_type)
                .unwrap_or(HeaderValue::from_static("application/octet-stream"));
            (
                [
                    (header::CONTENT_TYPE, ct),
                    (
                        header::CONTENT_DISPOSITION,
                        HeaderValue::from_static("inline"),
                    ),
                    (
                        header::X_CONTENT_TYPE_OPTIONS,
                        HeaderValue::from_static("nosniff"),
                    ),
                    // uploaded content must not run scripts in the admin origin
                    (
                        header::CONTENT_SECURITY_POLICY,
                        HeaderValue::from_static("sandbox"),
                    ),
                ],
                body,
            )
                .into_response()
        }
        Ok(None) => StatusCode::NOT_FOUND.into_response(),
        Err(e) => internal(e),
    }
}

#[derive(Deserialize)]
struct ExpiryBody {
    at: Option<u64>,
}

async fn set_expiry(
    State(s): State<Store>,
    Query(q): Query<FileQ>,
    Json(b): Json<ExpiryBody>,
) -> Response {
    match s.set_expiry(&q.bucket, &q.path, b.at).await {
        Ok(true) => match s.expires_at(&q.bucket, &q.path).await {
            Ok(exp) => Json(json!({ "expires_at": exp })).into_response(),
            Err(e) => internal(e),
        },
        Ok(false) => StatusCode::NOT_FOUND.into_response(),
        Err(e) => internal(e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use axum::http::Request;
    use tower::ServiceExt;

    async fn status(site: Option<&str>) -> StatusCode {
        let app = Router::new()
            .route("/", get(|| async { "ok" }))
            .layer(middleware::from_fn(same_origin));
        let mut r = Request::builder().uri("/");
        if let Some(s) = site {
            r = r.header("sec-fetch-site", s);
        }
        app.oneshot(r.body(Body::empty()).unwrap())
            .await
            .unwrap()
            .status()
    }

    #[tokio::test]
    async fn sec_fetch_site() {
        assert_eq!(status(Some("same-origin")).await, StatusCode::OK);
        assert_eq!(status(Some("none")).await, StatusCode::OK);
        assert_eq!(status(Some("cross-site")).await, StatusCode::FORBIDDEN);
        assert_eq!(status(Some("same-site")).await, StatusCode::FORBIDDEN);
        assert_eq!(status(None).await, StatusCode::FORBIDDEN);
    }

    /// Needs S3DER_TEST_REDIS (a Redis URL); skipped otherwise.
    #[tokio::test]
    async fn s3_and_admin_end_to_end() {
        use http_body_util::BodyExt;
        let Ok(url) = std::env::var("S3DER_TEST_REDIS") else {
            return;
        };
        let store = Store::connect(&url, 100).await.unwrap();
        let s3 = crate::s3::router(store.clone());
        let admin = router(store);
        let bucket = format!("it{}", std::process::id());

        let put = Request::put(format!("/{bucket}/dir/a%20b.txt"))
            .header("content-type", "text/plain")
            .body(Body::from("hello"))
            .unwrap();
        assert_eq!(
            s3.clone().oneshot(put).await.unwrap().status(),
            StatusCode::OK
        );

        let get = Request::get(format!("/{bucket}/dir/a%20b.txt"))
            .body(Body::empty())
            .unwrap();
        let resp = s3.clone().oneshot(get).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        assert_eq!(
            &resp.into_body().collect().await.unwrap().to_bytes()[..],
            b"hello"
        );

        let list = Request::get(format!("/{bucket}?list-type=2"))
            .body(Body::empty())
            .unwrap();
        let body = s3
            .clone()
            .oneshot(list)
            .await
            .unwrap()
            .into_body()
            .collect()
            .await
            .unwrap()
            .to_bytes();
        assert!(String::from_utf8_lossy(&body).contains("<Key>dir/a b.txt</Key>"));

        let q = format!("bucket={bucket}&path=dir%2Fa%20b.txt");
        let set = Request::post(format!("/api/expiry?{q}"))
            .header("sec-fetch-site", "same-origin")
            .header("content-type", "application/json")
            .body(Body::from(r#"{"at":4102444800}"#))
            .unwrap();
        let body = admin
            .clone()
            .oneshot(set)
            .await
            .unwrap()
            .into_body()
            .collect()
            .await
            .unwrap()
            .to_bytes();
        assert_eq!(&body[..], br#"{"expires_at":4102444800}"#);

        let off = Request::post(format!("/api/expiry?{q}"))
            .header("sec-fetch-site", "none")
            .header("content-type", "application/json")
            .body(Body::from(r#"{"at":null}"#))
            .unwrap();
        let body = admin
            .clone()
            .oneshot(off)
            .await
            .unwrap()
            .into_body()
            .collect()
            .await
            .unwrap()
            .to_bytes();
        assert_eq!(&body[..], br#"{"expires_at":null}"#);

        let view = Request::get(format!("/file?{q}"))
            .header("sec-fetch-site", "same-origin")
            .body(Body::empty())
            .unwrap();
        let resp = admin.oneshot(view).await.unwrap();
        assert_eq!(resp.headers()["content-security-policy"], "sandbox");

        let del = Request::delete(format!("/{bucket}/dir/a%20b.txt"))
            .body(Body::empty())
            .unwrap();
        assert_eq!(
            s3.oneshot(del).await.unwrap().status(),
            StatusCode::NO_CONTENT
        );
    }
}
