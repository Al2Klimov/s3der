mod admin;
mod config;
mod log;
mod notify;
mod s3;
mod store;

use config::{Addr, Config};
use store::Store;

enum Listener {
    Tcp(tokio::net::TcpListener),
    #[cfg(unix)]
    Unix(tokio::net::UnixListener),
}

async fn bind(addr: &Addr) -> Result<Listener, String> {
    match addr {
        Addr::Tcp(a) => tokio::net::TcpListener::bind(a)
            .await
            .map(Listener::Tcp)
            .map_err(|e| format!("binding {a}: {e}")),
        #[cfg(unix)]
        Addr::Unix(p) => {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::remove_file(p);
            let l = tokio::net::UnixListener::bind(p).map_err(|e| format!("binding {p}: {e}"))?;
            std::fs::set_permissions(p, std::fs::Permissions::from_mode(0o660))
                .map_err(|e| format!("chmod {p}: {e}"))?;
            Ok(Listener::Unix(l))
        }
        #[cfg(not(unix))]
        Addr::Unix(p) => Err(format!("unix sockets are unsupported here: {p}")),
    }
}

async fn serve(l: Listener, app: axum::Router) -> std::io::Result<()> {
    match l {
        Listener::Tcp(l) => axum::serve(l, app).await,
        #[cfg(unix)]
        Listener::Unix(l) => axum::serve(l, app).await,
    }
}

async fn run() -> Result<(), String> {
    let cfg = Config::from_env()?;
    let store = Store::connect(&cfg.redis, cfg.expiry).await?;

    let s3_l = bind(&cfg.s3).await?;
    let admin_l = bind(&cfg.admin).await?;
    log!("S3 listening on {}, admin on {}", cfg.s3, cfg.admin);

    if let Err(e) = notify::ready() {
        log!("sd_notify failed: {e}");
    }

    let (a, b) = tokio::join!(
        serve(s3_l, s3::router(store.clone())),
        serve(admin_l, admin::router(store))
    );
    a.and(b).map_err(|e| format!("serving: {e}"))
}

#[tokio::main]
async fn main() {
    if let Err(e) = run().await {
        log!("error: {e}");
        std::process::exit(1);
    }
}
