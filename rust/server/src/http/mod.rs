pub mod cache;
pub mod router;
pub mod support;

use std::{sync::Arc, time::Duration};

use axum::{http::StatusCode, response::Response};
use sqlx::MySqlPool;
use tokio::net::TcpListener;

use crate::{
    admin,
    backups::Backups,
    config::Config,
    db::settings::Settings,
    domain::setting_key::CUR_ROUND,
    http::support::{private, unavailable},
    integrations::telemetry,
};

#[derive(Clone)]
pub struct App {
    pub db: MySqlPool,
    pub public_cache: Arc<cache::PublicCache>,
    pub cache_public_pages: bool,
    pub cache_shared_public_pages: bool,
    pub cache_revalidate_window: Duration,
    pub backups: Arc<Backups>,
    pub django_secret: Option<Arc<str>>,
    pub admin_notice_key: Arc<aws_lc_rs::hmac::Key>,
}

pub async fn serve(config: Config, db: MySqlPool) -> Result<(), &'static str> {
    let _telemetry = telemetry::init();
    let listener = TcpListener::bind(config.listen)
        .await
        .map_err(|_| "Could not bind the MIT-Tab HTTP listener")?;
    crate::render::legacy_html::warm_public_shell();
    let cache_revalidate_ms = std::env::var("MITTAB_PUBLIC_CACHE_REVALIDATE_MS")
        .ok()
        .and_then(|value| value.trim().parse::<u64>().ok())
        .map_or(1_000, |value| value.min(10_000));
    let app = router::build(App {
        db,
        public_cache: Arc::default(),
        cache_public_pages: std::env::var("MITTAB_DISABLE_ORIGIN_CACHE").as_deref() != Ok("1"),
        cache_shared_public_pages: std::env::var("MITTAB_SHARED_PUBLIC_CACHE").as_deref()
            != Ok("0"),
        cache_revalidate_window: Duration::from_millis(cache_revalidate_ms),
        backups: Arc::new(config.backups),
        // A stable form key allows in-flight edits to survive a restart
        // without opting into acceptance of legacy Django sessions.
        admin_notice_key: Arc::new(admin::html::notice_key(
            config
                .signing_key
                .as_deref()
                .or(config.django_secret.as_deref()),
        )?),
        django_secret: config.django_secret.map(Arc::from),
    });
    eprintln!(
        "MIT-Tab listening on {}",
        listener
            .local_addr()
            .map_err(|_| "Could not determine listen address")?
    );
    axum::serve(listener, app)
        .with_graceful_shutdown(shutdown())
        .await
        .map_err(|_| "The MIT-Tab HTTP server stopped unexpectedly")
}

async fn shutdown() {
    #[cfg(unix)]
    if let Ok(mut terminate) =
        tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
    {
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {}
            _ = terminate.recv() => {}
        }
        return;
    }
    let _ = tokio::signal::ctrl_c().await;
}

// A session lookup can stall before the probe itself reaches the database.
async fn bound_health_probe(
    request: axum::extract::Request,
    next: axum::middleware::Next,
) -> Response {
    tokio::time::timeout(Duration::from_secs(2), next.run(request))
        .await
        .unwrap_or_else(|_| unavailable())
}

async fn health(axum::extract::State(app): axum::extract::State<App>) -> Response {
    let Ok(mut db) = app.db.acquire().await else {
        return unavailable();
    };
    match Settings::load(&mut db, &[CUR_ROUND]).await {
        Ok(settings) if settings.integer(CUR_ROUND, 0) > 0 => private((StatusCode::OK, "OK")),
        _ => unavailable(),
    }
}
