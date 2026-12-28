use std::{collections::HashMap, path::PathBuf, sync::LazyLock};

use aws_lc_rs::digest;
use axum::{
    body::Bytes,
    extract::Path,
    http::{HeaderMap, StatusCode, header},
    response::{Html, IntoResponse, Response},
};
use minijinja::{Environment, Value};
use serde::{Deserialize, Serialize};

use crate::{
    auth::legacy_session::{Actor, cookie},
    auth::login,
    private, unavailable,
};

static ENV: LazyLock<Environment<'static>> = LazyLock::new(|| {
    let mut env = Environment::new();
    for (name, source) in [
        (
            "tournament_maintenance.html",
            include_str!("../../templates/tournament_maintenance.html"),
        ),
        (
            "diagnostics.html",
            include_str!("../../templates/diagnostics.html"),
        ),
        ("base.html", include_str!("../../templates/base.html")),
        (
            "staff_roster_delete.html",
            include_str!("../../templates/staff_roster_delete.html"),
        ),
        (
            "scratches_delete.html",
            include_str!("../../templates/scratches_delete.html"),
        ),
        (
            "staff_round_edit.html",
            include_str!("../../templates/staff_round_edit.html"),
        ),
        (
            "staff_round_choices.html",
            include_str!("../../templates/staff_round_choices.html"),
        ),
        (
            "backup_detail.html",
            include_str!("../../templates/backup_detail.html"),
        ),
        ("error.html", include_str!("../../templates/error.html")),
    ] {
        env.add_template(name, source)
            .expect("built-in page template");
    }
    env.add_function("webpack_files", webpack_files);
    env
});

#[derive(Default, Deserialize)]
struct WebpackManifest {
    chunks: HashMap<String, Vec<String>>,
}

static WEBPACK: LazyLock<WebpackManifest> = LazyLock::new(|| {
    let path =
        std::env::var_os("MITTAB_WEBPACK_STATS").unwrap_or_else(|| "webpack-stats.json".into());
    std::fs::read(path)
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default()
});

pub(crate) fn warm_webpack() {
    let _ = &*WEBPACK;
    let _ = &*BUNDLES;
}

pub(crate) fn static_root() -> PathBuf {
    std::env::var_os("MITTAB_STATIC_ROOT")
        .unwrap_or_else(|| "staticfiles".into())
        .into()
}

/// One of our own scripts or styles. Its link carries a digest of its content, so a browser can
/// keep it for a year instead of asking on every page view whether it changed.
struct Bundle {
    digest: String,
    kind: &'static str,
    body: Bytes,
}

static BUNDLES: LazyLock<HashMap<String, Bundle>> = LazyLock::new(|| {
    // webpack rewrites these files while the development server is running.
    if std::env::var("MITTAB_ENV").is_ok_and(|value| value == "development") {
        return HashMap::new();
    }
    std::fs::read_dir(static_root().join("webpack_bundles"))
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|entry| {
            let path = entry.path();
            let kind = match path.extension()?.to_str()? {
                "css" => "text/css; charset=utf-8",
                "js" => "text/javascript; charset=utf-8",
                // Scripts name the file that holds their licences.
                "txt" => "text/plain; charset=utf-8",
                _ => return None,
            };
            let body = Bytes::from(std::fs::read(&path).ok()?);
            let digest = hex::encode(&digest::digest(&digest::SHA256, &body).as_ref()[..8]);
            Some((
                entry.file_name().into_string().ok()?,
                Bundle { digest, kind, body },
            ))
        })
        .collect()
});

pub async fn bundle(Path((digest, name)): Path<(String, String)>) -> Response {
    let Some(bundle) = BUNDLES.get(&name) else {
        return (StatusCode::NOT_FOUND, [(header::CACHE_CONTROL, "no-store")]).into_response();
    };
    // During a deploy, a page and its styles can come from different versions. The page gets the
    // styles we have, but nothing may keep them under the other version's link.
    let cache = if digest == bundle.digest {
        "public, max-age=31536000, immutable"
    } else {
        "no-store"
    };
    (
        [
            (header::CONTENT_TYPE, bundle.kind),
            (header::CACHE_CONTROL, cache),
        ],
        bundle.body.clone(),
    )
        .into_response()
}

#[derive(Serialize)]
struct Asset {
    href: String,
    stylesheet: bool,
}

fn webpack_files(bundle: String) -> Value {
    Value::from_serialize(bundle_assets(bundle))
}

pub fn legacy_bundle(bundle: String, kind: Option<String>) -> Value {
    let tags = bundle_assets(bundle)
        .into_iter()
        .filter(|asset| {
            kind.as_deref()
                .is_none_or(|kind| asset.stylesheet == (kind == "css"))
        })
        .map(|asset| {
            if asset.stylesheet {
                format!("<link href=\"{}\" rel=\"stylesheet\"/>", asset.href)
            } else {
                format!("<script src=\"{}\"></script>", asset.href)
            }
        })
        .collect::<Vec<_>>()
        .join("\n");
    Value::from_safe_string(tags)
}

fn bundle_assets(bundle: String) -> Vec<Asset> {
    let files = WEBPACK
        .chunks
        .get(&bundle)
        .cloned()
        .unwrap_or_else(|| vec![format!("{bundle}.css")]);
    files
        .into_iter()
        .filter(|name| {
            name.bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b"-_.".contains(&byte))
                && (name.ends_with(".css") || name.ends_with(".js"))
        })
        .map(|name| Asset {
            stylesheet: name.ends_with(".css"),
            href: match BUNDLES.get(&name) {
                Some(bundle) => format!("/bundles/{}/{name}", bundle.digest),
                None => format!("/static/webpack_bundles/{name}"),
            },
        })
        .collect()
}

#[derive(Serialize)]
pub struct Navigation {
    pub authenticated: bool,
    pub board: bool,
    pub tab: bool,
    pub motions_enabled: bool,
    pub teams_public: bool,
    pub judges_public: bool,
}

impl Navigation {
    pub fn new(actor: Actor, motions_enabled: bool) -> Self {
        Self {
            authenticated: !matches!(actor, Actor::Anonymous),
            board: matches!(actor, Actor::User { board: true, .. }),
            tab: matches!(
                actor,
                Actor::User {
                    board: false,
                    superuser: true,
                    ..
                }
            ),
            motions_enabled,
            teams_public: false,
            judges_public: false,
        }
    }
}

pub fn render(template: &str, context: Value, status: StatusCode) -> Response {
    let rendered = ENV
        .get_template(template)
        .and_then(|page| page.render(context));
    match rendered {
        Ok(page) => private((status, Html(page))),
        Err(_) => unavailable(),
    }
}

pub fn page_csrf(headers: &HeaderMap) -> Result<String, &'static str> {
    match cookie(headers, "csrftoken").filter(|value| login::valid_csrf_token(value)) {
        Some(token) => Ok(token.into()),
        None => login::new_csrf_code(),
    }
}

pub fn form_response(mut response: Response, headers: &HeaderMap, csrf: &str) -> Response {
    if cookie(headers, "csrftoken") != Some(csrf) {
        login::set_cookie(
            &mut response,
            "csrftoken",
            csrf,
            31_449_600,
            login::secure_request(headers),
            false,
        );
    }
    response
}
