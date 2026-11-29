use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use redis::aio::ConnectionManager;
use redis::{AsyncCommands, Script};
use serde::{Deserialize, Serialize};
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::time::{SystemTime, UNIX_EPOCH};

pub const MIN_REDIS_VERSION: (u64, u64, u64) = (6, 0, 0); // SET ... KEEPTTL

const PUT: &str = r#"
if redis.call('EXISTS', KEYS[1]) == 1 then
  redis.call('SET', KEYS[1], ARGV[1], 'KEEPTTL')
  redis.call('SET', KEYS[2], ARGV[2], 'KEEPTTL')
else
  redis.call('SET', KEYS[1], ARGV[1], 'EX', ARGV[3])
  redis.call('SET', KEYS[2], ARGV[2], 'EX', ARGV[3])
end
return 1
"#;

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct Meta {
    pub content_type: String,
    pub size: u64,
    pub modified: u64,
    pub etag: String,
}

impl Meta {
    pub fn new(content_type: String, body: &[u8]) -> Self {
        let mut h = DefaultHasher::new();
        body.hash(&mut h);
        Meta {
            content_type,
            size: body.len() as u64,
            modified: SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(0, |d| d.as_secs()),
            etag: format!("{:016x}", h.finish()),
        }
    }
}

pub fn enc(s: &str) -> String {
    URL_SAFE_NO_PAD.encode(s)
}

pub fn dec(s: &str) -> Option<String> {
    String::from_utf8(URL_SAFE_NO_PAD.decode(s).ok()?).ok()
}

pub fn content_key(bucket: &str, path: &str) -> String {
    format!("s3der:v1:content:{}:{}", enc(bucket), enc(path))
}

pub fn meta_key(bucket: &str, path: &str) -> String {
    format!("s3der:v1:meta:{}:{}", enc(bucket), enc(path))
}

/// Parses `redis_version:X.Y.Z` out of an INFO reply.
pub fn parse_version(info: &str) -> Option<(u64, u64, u64)> {
    let v = info
        .lines()
        .find_map(|l| l.trim().strip_prefix("redis_version:"))?;
    let mut it = v
        .split(|c: char| !c.is_ascii_digit())
        .map(|p| p.parse::<u64>());
    Some((
        it.next()?.ok()?,
        it.next()?.ok()?,
        it.next().and_then(|r| r.ok()).unwrap_or(0),
    ))
}

#[derive(Clone)]
pub struct Store {
    conn: ConnectionManager,
    expiry: u64,
}

pub type Result<T> = std::result::Result<T, redis::RedisError>;

impl Store {
    pub async fn connect(url: &str, expiry: u64) -> std::result::Result<Self, String> {
        let client = redis::Client::open(url).map_err(|e| format!("S3DER_REDIS: {e}"))?;
        let mut conn = ConnectionManager::new(client)
            .await
            .map_err(|e| format!("connecting to Redis: {e}"))?;
        let info: String = redis::cmd("INFO")
            .arg("server")
            .query_async(&mut conn)
            .await
            .map_err(|e| format!("querying Redis version: {e}"))?;
        let v = parse_version(&info).ok_or("can't determine Redis version")?;
        if v < MIN_REDIS_VERSION {
            return Err(format!(
                "Redis {}.{}.{} is too old, need at least {}.{}.{}",
                v.0, v.1, v.2, MIN_REDIS_VERSION.0, MIN_REDIS_VERSION.1, MIN_REDIS_VERSION.2
            ));
        }
        Ok(Store { conn, expiry })
    }

    pub async fn put(&self, bucket: &str, path: &str, body: &[u8], meta: &Meta) -> Result<()> {
        let mut c = self.conn.clone();
        Script::new(PUT)
            .key(content_key(bucket, path))
            .key(meta_key(bucket, path))
            .arg(body)
            .arg(serde_json::to_vec(meta).expect("serializable"))
            .arg(self.expiry)
            .invoke_async::<i64>(&mut c)
            .await?;
        Ok(())
    }

    pub async fn head(&self, bucket: &str, path: &str) -> Result<Option<Meta>> {
        let mut c = self.conn.clone();
        let raw: Option<Vec<u8>> = c.get(meta_key(bucket, path)).await?;
        Ok(raw.and_then(|r| serde_json::from_slice(&r).ok()))
    }

    pub async fn get(&self, bucket: &str, path: &str) -> Result<Option<(Meta, Vec<u8>)>> {
        let mut c = self.conn.clone();
        let (m, b): (Option<Vec<u8>>, Option<Vec<u8>>) = redis::pipe()
            .atomic()
            .get(meta_key(bucket, path))
            .get(content_key(bucket, path))
            .query_async(&mut c)
            .await?;
        Ok(match (m.and_then(|m| serde_json::from_slice(&m).ok()), b) {
            (Some(m), Some(b)) => Some((m, b)),
            _ => None,
        })
    }

    pub async fn delete(&self, bucket: &str, path: &str) -> Result<()> {
        let mut c = self.conn.clone();
        redis::pipe()
            .atomic()
            .del(&[meta_key(bucket, path), content_key(bucket, path)][..])
            .ignore()
            .query_async(&mut c)
            .await
    }

    async fn scan(&self, pattern: String) -> Result<Vec<String>> {
        let mut c = self.conn.clone();
        let mut cursor = 0u64;
        let mut out = Vec::new();
        loop {
            let (next, keys): (u64, Vec<String>) = redis::cmd("SCAN")
                .arg(cursor)
                .arg("MATCH")
                .arg(&pattern)
                .arg("COUNT")
                .arg(1000)
                .query_async(&mut c)
                .await?;
            out.extend(keys);
            cursor = next;
            if cursor == 0 {
                break;
            }
        }
        out.sort();
        out.dedup();
        Ok(out)
    }

    pub async fn buckets(&self) -> Result<Vec<String>> {
        let mut out: Vec<String> = self
            .scan("s3der:v1:meta:*".into())
            .await?
            .iter()
            .filter_map(|k| dec(k.strip_prefix("s3der:v1:meta:")?.split(':').next()?))
            .collect();
        out.sort();
        out.dedup();
        Ok(out)
    }

    /// Files of a bucket, most recently modified first, with absolute
    /// expiry time (unix seconds) if any.
    pub async fn list(&self, bucket: &str) -> Result<Vec<(String, Meta, Option<u64>)>> {
        let prefix = format!("s3der:v1:meta:{}:", enc(bucket));
        let keys = self.scan(format!("{prefix}*")).await?;
        let mut out = Vec::new();
        let mut c = self.conn.clone();
        for chunk in keys.chunks(500) {
            let mut pipe = redis::pipe();
            pipe.atomic();
            for k in chunk {
                pipe.get(k).pttl(k);
            }
            let rows: Vec<(Option<Vec<u8>>, i64)> = pipe.query_async(&mut c).await?;
            let now = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(0, |d| d.as_millis() as u64);
            for (k, (raw, ttl)) in chunk.iter().zip(rows) {
                let (Some(path), Some(meta)) = (
                    k.strip_prefix(&prefix).and_then(dec),
                    raw.and_then(|r| serde_json::from_slice::<Meta>(&r).ok()),
                ) else {
                    continue;
                };
                let exp = (ttl >= 0).then(|| (now + ttl as u64) / 1000);
                out.push((path, meta, exp));
            }
        }
        out.sort_by(|a, b| b.1.modified.cmp(&a.1.modified).then(a.0.cmp(&b.0)));
        Ok(out)
    }

    pub async fn expires_at(&self, bucket: &str, path: &str) -> Result<Option<u64>> {
        let mut c = self.conn.clone();
        let ttl: i64 = c.pttl(meta_key(bucket, path)).await?;
        Ok((ttl >= 0).then(|| {
            let now = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(0, |d| d.as_millis() as u64);
            (now + ttl as u64) / 1000
        }))
    }

    /// Sets (unix seconds) or disables the absolute expiry; false if the file doesn't exist.
    pub async fn set_expiry(&self, bucket: &str, path: &str, at: Option<u64>) -> Result<bool> {
        let mut c = self.conn.clone();
        let keys = [content_key(bucket, path), meta_key(bucket, path)];
        let mut pipe = redis::pipe();
        pipe.atomic();
        for k in &keys {
            match at {
                Some(at) => pipe.cmd("PEXPIREAT").arg(k).arg(at.saturating_mul(1000)),
                None => pipe.persist(k),
            };
        }
        // PERSIST returns 0 for keys without TTL, so check existence in the same transaction
        pipe.exists(&keys[..]);
        let r: Vec<i64> = pipe.query_async(&mut c).await?;
        Ok(r.last() == Some(&2))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_roundtrip() {
        assert_eq!(dec(&enc("a/b:c ü")).unwrap(), "a/b:c ü");
        let k = content_key("b", "x/y");
        assert!(k.starts_with("s3der:v1:content:"));
        assert_eq!(k.matches(':').count(), 4);
        assert!(meta_key("b", "x/y").starts_with("s3der:v1:meta:"));
    }

    #[test]
    fn versions() {
        let i = "# Server\r\nredis_version:7.2.4\r\nos:Linux\r\n";
        assert_eq!(parse_version(i), Some((7, 2, 4)));
        assert_eq!(parse_version("redis_version:8.0-rc1\r\n"), Some((8, 0, 0)));
        assert_eq!(parse_version("nothing"), None);
        assert!((5, 9, 9) < MIN_REDIS_VERSION);
    }
}
