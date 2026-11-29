use crate::log;
use crate::store::{Meta, Store};
use axum::Router;
use axum::body::Bytes;
use axum::extract::{DefaultBodyLimit, Path, Query, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use std::collections::{BTreeMap, BTreeSet};

const MAX_BODY: usize = 512 * 1024 * 1024;

pub fn router(store: Store) -> Router {
    Router::new()
        .route("/", get(list_buckets))
        .route(
            "/{bucket}",
            get(list_objects)
                .head(head_bucket)
                .put(head_bucket)
                .delete(delete_bucket),
        )
        .route(
            "/{bucket}/",
            get(list_objects)
                .head(head_bucket)
                .put(head_bucket)
                .delete(delete_bucket),
        )
        .route(
            "/{bucket}/{*key}",
            get(get_object)
                .head(head_object)
                .put(put_object)
                .delete(delete_object),
        )
        .layer(DefaultBodyLimit::max(MAX_BODY))
        .with_state(store)
}

pub fn xml_escape(s: &str) -> String {
    let mut o = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => o.push_str("&amp;"),
            '<' => o.push_str("&lt;"),
            '>' => o.push_str("&gt;"),
            '"' => o.push_str("&quot;"),
            '\'' => o.push_str("&apos;"),
            c => o.push(c),
        }
    }
    o
}

/// Unix seconds to e.g. 2006-02-03T16:45:09.000Z
pub fn iso8601(secs: u64) -> String {
    let days = (secs / 86400) as i64;
    let rem = secs % 86400;
    // civil-from-days (Howard Hinnant)
    let z = days + 719468;
    let era = z.div_euclid(146097);
    let doe = z.rem_euclid(146097);
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!(
        "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}.000Z",
        rem / 3600,
        rem % 3600 / 60,
        rem % 60
    )
}

/// Decodes an `aws-chunked` body (chunk signatures are ignored).
pub fn decode_aws_chunked(mut b: &[u8]) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    loop {
        let eol = b.windows(2).position(|w| w == b"\r\n")?;
        let head = std::str::from_utf8(&b[..eol]).ok()?;
        let size = usize::from_str_radix(head.split(';').next()?.trim(), 16).ok()?;
        b = &b[eol + 2..];
        if size == 0 {
            return Some(out);
        }
        if b.len() < size + 2 || &b[size..size + 2] != b"\r\n" {
            return None;
        }
        out.extend_from_slice(&b[..size]);
        b = &b[size + 2..];
    }
}

fn is_aws_chunked(h: &HeaderMap) -> bool {
    let has = |n: &str, p: &str| {
        h.get(n)
            .and_then(|v| v.to_str().ok())
            .is_some_and(|v| v.contains(p))
    };
    has("content-encoding", "aws-chunked") || has("x-amz-content-sha256", "STREAMING-")
}

fn xml(status: StatusCode, body: String) -> Response {
    (
        status,
        [(header::CONTENT_TYPE, "application/xml")],
        format!("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n{body}"),
    )
        .into_response()
}

fn err(status: StatusCode, code: &str, msg: &str) -> Response {
    xml(
        status,
        format!(
            "<Error><Code>{code}</Code><Message>{}</Message></Error>",
            xml_escape(msg)
        ),
    )
}

fn internal(e: redis::RedisError) -> Response {
    log!("Redis error: {e}");
    err(
        StatusCode::INTERNAL_SERVER_ERROR,
        "InternalError",
        "storage failure",
    )
}

fn object_headers(m: &Meta) -> HeaderMap {
    let mut h = HeaderMap::new();
    if let Ok(v) = HeaderValue::from_str(&m.content_type) {
        h.insert(header::CONTENT_TYPE, v);
    }
    h.insert(header::CONTENT_LENGTH, HeaderValue::from(m.size));
    h.insert(
        header::ETAG,
        HeaderValue::from_str(&format!("\"{}\"", m.etag)).expect("hex"),
    );
    h.insert(
        header::LAST_MODIFIED,
        HeaderValue::from_str(&http_date(m.modified)).expect("ascii"),
    );
    h
}

pub fn http_date(secs: u64) -> String {
    const DAYS: [&str; 7] = ["Thu", "Fri", "Sat", "Sun", "Mon", "Tue", "Wed"];
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let iso = iso8601(secs); // YYYY-MM-DDTHH:MM:SS.000Z
    let month: usize = iso[5..7].parse().unwrap_or(1);
    format!(
        "{}, {} {} {} {} GMT",
        DAYS[(secs / 86400 % 7) as usize],
        &iso[8..10],
        MONTHS[month - 1],
        &iso[0..4],
        &iso[11..19]
    )
}

async fn list_buckets(State(s): State<Store>) -> Response {
    match s.buckets().await {
        Ok(b) => {
            let items: String = b
                .iter()
                .map(|n| {
                    format!(
                        "<Bucket><Name>{}</Name><CreationDate>{}</CreationDate></Bucket>",
                        xml_escape(n),
                        iso8601(0)
                    )
                })
                .collect();
            xml(
                StatusCode::OK,
                format!(
                    "<ListAllMyBucketsResult><Owner><ID>s3der</ID></Owner><Buckets>{items}</Buckets></ListAllMyBucketsResult>"
                ),
            )
        }
        Err(e) => internal(e),
    }
}

async fn head_bucket(Path(_): Path<String>) -> StatusCode {
    StatusCode::OK
}

async fn delete_bucket(Path(_): Path<String>) -> StatusCode {
    StatusCode::NO_CONTENT
}

async fn list_objects(
    State(s): State<Store>,
    Path(bucket): Path<String>,
    Query(q): Query<BTreeMap<String, String>>,
) -> Response {
    let files = match s.list(&bucket).await {
        Ok(f) => f,
        Err(e) => return internal(e),
    };
    let prefix = q.get("prefix").map_or("", String::as_str);
    let delim = q.get("delimiter").filter(|d| !d.is_empty());
    let max = q
        .get("max-keys")
        .and_then(|m| m.parse::<usize>().ok())
        .unwrap_or(1000)
        .min(1000);
    let start = q
        .get("continuation-token")
        .or_else(|| q.get("start-after"))
        .or_else(|| q.get("marker"))
        .map_or("", String::as_str);

    let mut files: Vec<_> = files
        .into_iter()
        .filter(|(p, ..)| p.starts_with(prefix) && p.as_str() > start)
        .collect();
    files.sort_by(|a, b| a.0.cmp(&b.0));

    let mut contents = String::new();
    let mut commons = BTreeSet::new();
    let mut count = 0;
    let mut truncated = false;
    let mut last = String::new();
    for (p, m, _) in &files {
        if let Some(d) = delim {
            if let Some(i) = p[prefix.len()..].find(d.as_str()) {
                let cp = &p[..prefix.len() + i + d.len()];
                if commons.contains(cp) {
                    last = p.clone();
                    continue;
                }
                if count >= max {
                    truncated = true;
                    break;
                }
                commons.insert(cp.to_string());
                count += 1;
                last = p.clone();
                continue;
            }
        }
        if count >= max {
            truncated = true;
            break;
        }
        count += 1;
        last = p.clone();
        contents.push_str(&format!(
            "<Contents><Key>{}</Key><LastModified>{}</LastModified><ETag>&quot;{}&quot;</ETag><Size>{}</Size><StorageClass>STANDARD</StorageClass></Contents>",
            xml_escape(p),
            iso8601(m.modified),
            m.etag,
            m.size
        ));
    }
    let cps: String = commons
        .iter()
        .map(|c| {
            format!(
                "<CommonPrefixes><Prefix>{}</Prefix></CommonPrefixes>",
                xml_escape(c)
            )
        })
        .collect();
    let next = if truncated {
        format!(
            "<NextContinuationToken>{0}</NextContinuationToken><NextMarker>{0}</NextMarker>",
            xml_escape(&last)
        )
    } else {
        String::new()
    };
    xml(
        StatusCode::OK,
        format!(
            "<ListBucketResult><Name>{}</Name><Prefix>{}</Prefix><KeyCount>{count}</KeyCount><MaxKeys>{max}</MaxKeys><IsTruncated>{truncated}</IsTruncated>{next}{contents}{cps}</ListBucketResult>",
            xml_escape(&bucket),
            xml_escape(prefix)
        ),
    )
}

fn no_such_key() -> Response {
    err(
        StatusCode::NOT_FOUND,
        "NoSuchKey",
        "The specified key does not exist.",
    )
}

async fn put_object(
    State(s): State<Store>,
    Path((bucket, key)): Path<(String, String)>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let body = if is_aws_chunked(&headers) {
        match decode_aws_chunked(&body) {
            Some(b) => b,
            None => {
                return err(
                    StatusCode::BAD_REQUEST,
                    "IncompleteBody",
                    "bad aws-chunked body",
                );
            }
        }
    } else {
        body.to_vec()
    };
    let ct = headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("binary/octet-stream")
        .to_string();
    let meta = Meta::new(ct, &body);
    match s.put(&bucket, &key, &body, &meta).await {
        Ok(()) => (
            StatusCode::OK,
            [(header::ETAG, format!("\"{}\"", meta.etag))],
        )
            .into_response(),
        Err(e) => internal(e),
    }
}

async fn get_object(
    State(s): State<Store>,
    Path((bucket, key)): Path<(String, String)>,
) -> Response {
    match s.get(&bucket, &key).await {
        Ok(Some((m, b))) => (StatusCode::OK, object_headers(&m), b).into_response(),
        Ok(None) => no_such_key(),
        Err(e) => internal(e),
    }
}

async fn head_object(
    State(s): State<Store>,
    Path((bucket, key)): Path<(String, String)>,
) -> Response {
    match s.head(&bucket, &key).await {
        Ok(Some(m)) => (StatusCode::OK, object_headers(&m)).into_response(),
        Ok(None) => StatusCode::NOT_FOUND.into_response(),
        Err(e) => internal(e),
    }
}

async fn delete_object(
    State(s): State<Store>,
    Path((bucket, key)): Path<(String, String)>,
) -> Response {
    match s.delete(&bucket, &key).await {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(e) => internal(e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dates() {
        assert_eq!(iso8601(0), "1970-01-01T00:00:00.000Z");
        assert_eq!(iso8601(1_136_306_709), "2006-01-03T16:45:09.000Z");
        assert_eq!(http_date(0), "Thu, 01 Jan 1970 00:00:00 GMT");
        assert_eq!(http_date(1_136_306_709), "Tue, 03 Jan 2006 16:45:09 GMT");
    }

    #[test]
    fn chunked() {
        let body = b"5;chunk-signature=abc\r\nhello\r\n6\r\n world\r\n0;chunk-signature=x\r\n\r\n";
        assert_eq!(decode_aws_chunked(body).unwrap(), b"hello world");
        assert!(decode_aws_chunked(b"5\r\nhel").is_none());
    }

    #[test]
    fn escaping() {
        assert_eq!(xml_escape("<a&b>"), "&lt;a&amp;b&gt;");
    }
}
