use std::fmt;

#[derive(Debug, PartialEq, Eq, Clone)]
pub enum Addr {
    Tcp(String),
    Unix(String),
}

impl Addr {
    fn parse(var: &str, value: &str) -> Result<Self, String> {
        if value.starts_with('/') {
            return Ok(Addr::Unix(value.to_string()));
        }
        match value.rsplit_once(':') {
            Some((host, port)) if !host.is_empty() && port.parse::<u16>().is_ok() => {
                Ok(Addr::Tcp(value.to_string()))
            }
            _ => Err(format!("{var} must be HOST:PORT or /unix/socket")),
        }
    }
}

impl fmt::Display for Addr {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Addr::Tcp(s) | Addr::Unix(s) => f.write_str(s),
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub struct Config {
    pub expiry: u64,
    pub redis: String,
    pub s3: Addr,
    pub admin: Addr,
}

impl Config {
    pub fn from_lookup(get: impl Fn(&str) -> Option<String>) -> Result<Self, String> {
        let req = |name: &str| {
            get(name)
                .filter(|v| !v.is_empty())
                .ok_or_else(|| format!("{name} is required"))
        };

        let expiry = req("S3DER_EXPIRY")?
            .parse::<u64>()
            .ok()
            .filter(|&e| e > 0 && e <= i64::MAX as u64 / 1000)
            .ok_or("S3DER_EXPIRY must be a positive number of seconds")?;
        let redis = req("S3DER_REDIS")?;
        let s3 = Addr::parse("S3DER_S3", &req("S3DER_S3")?)?;
        let admin = Addr::parse("S3DER_ADMIN", &req("S3DER_ADMIN")?)?;

        Ok(Config {
            expiry,
            redis,
            s3,
            admin,
        })
    }

    pub fn from_env() -> Result<Self, String> {
        Self::from_lookup(|k| std::env::var(k).ok())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg(pairs: &[(&str, &str)]) -> Result<Config, String> {
        Config::from_lookup(|k| {
            pairs
                .iter()
                .find(|(n, _)| *n == k)
                .map(|(_, v)| v.to_string())
        })
    }

    const OK: [(&str, &str); 4] = [
        ("S3DER_EXPIRY", "60"),
        ("S3DER_REDIS", "redis://localhost/"),
        ("S3DER_S3", "127.0.0.1:9000"),
        ("S3DER_ADMIN", "/run/admin.sock"),
    ];

    #[test]
    fn valid() {
        let c = cfg(&OK).unwrap();
        assert_eq!(c.expiry, 60);
        assert_eq!(c.s3, Addr::Tcp("127.0.0.1:9000".into()));
        assert_eq!(c.admin, Addr::Unix("/run/admin.sock".into()));
    }

    #[test]
    fn each_var_required() {
        for (name, _) in OK {
            let rest: Vec<_> = OK.iter().copied().filter(|(n, _)| *n != name).collect();
            assert!(cfg(&rest).unwrap_err().contains(name));
        }
    }

    #[test]
    fn invalid_values() {
        for (name, bad) in [
            ("S3DER_EXPIRY", "0"),
            ("S3DER_EXPIRY", "abc"),
            ("S3DER_S3", "nocolon"),
            ("S3DER_ADMIN", "host:notaport"),
        ] {
            let mut v = OK.to_vec();
            v.retain(|(n, _)| *n != name);
            v.push((name, bad));
            assert!(cfg(&v).unwrap_err().contains(name));
        }
    }
}
