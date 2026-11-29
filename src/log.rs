use std::time::{SystemTime, UNIX_EPOCH};

pub fn clock(secs_since_epoch: u64) -> String {
    let s = secs_since_epoch % 86400;
    format!("{:02}:{:02}:{:02}", s / 3600, s % 3600 / 60, s % 60)
}

pub fn now() -> String {
    clock(
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_secs()),
    )
}

#[macro_export]
macro_rules! log {
    ($($arg:tt)*) => {
        eprintln!("{} {}", $crate::log::now(), format_args!($($arg)*))
    };
}

#[cfg(test)]
mod tests {
    #[test]
    fn clock_has_no_date() {
        assert_eq!(super::clock(0), "00:00:00");
        assert_eq!(super::clock(86400 + 3661), "01:01:01");
    }
}
