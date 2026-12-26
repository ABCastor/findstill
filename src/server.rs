use crate::{
    fetch,
    model::{self, QueryModel},
    store::{Store, public, strv},
    thumbnails, video_store,
};
use anyhow::{Context, Result, ensure};
use axum::{
    Json, Router,
    body::Body,
    extract::{Query, Request, State},
    http::{HeaderValue, Method, StatusCode},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use serde_json::{Value, json};
use std::{
    path::PathBuf,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tokio::sync::Semaphore;
static STATIC: include_dir::Dir = include_dir::include_dir!("$CARGO_MANIFEST_DIR/static");
pub fn file(name: &str) -> Result<Vec<u8>> {
    ensure!(
        !name.is_empty()
            && name
                .split('/')
                .all(|s| !s.is_empty() && !s.starts_with('.') && !s.contains('\\'))
    );
    if let Some(root) = std::env::var_os("FINDSTILL_STATIC_DIR") {
        let root = PathBuf::from(root).canonicalize()?;
        let p = root.join(name).canonicalize()?;
        ensure!(p.starts_with(root));
        return Ok(std::fs::read(p)?);
    }
    Ok(STATIC
        .get_file(name)
        .context("Not found")?
        .contents()
        .to_vec())
}
fn error(code: StatusCode, s: &str) -> Response {
    (code, Json(json!({"detail":s}))).into_response()
}
fn bytes(data: Vec<u8>, mime: &'static str) -> Response {
    ([("content-type", mime)], Body::from(data)).into_response()
}
async fn static_file(uri: axum::http::Uri) -> Response {
    let name = match uri.path() {
        "/" => "index.html",
        "/favicon.svg" => "favicon.svg",
        p => p.trim_start_matches("/static/"),
    };
    let mime = match name.rsplit('.').next().unwrap_or("") {
        "html" => "text/html; charset=utf-8",
        "css" => "text/css",
        "js" => "text/javascript",
        "svg" => "image/svg+xml",
        "woff2" => "font/woff2",
        "png" => "image/png",
        "jpg" => "image/jpeg",
        _ => "application/octet-stream",
    };
    match file(name) {
        Ok(data) => bytes(data, mime),
        Err(_) => StatusCode::NOT_FOUND.into_response(),
    }
}
async fn secure(req: Request, next: Next) -> Response {
    let headers = req.headers();
    let header = |k: &str| headers.get(k).and_then(|v| v.to_str().ok()).unwrap_or("");
    let host = header("host");
    let origin = header("origin");
    let nav = req.method() == Method::GET
        && req.uri().path() == "/"
        && header("sec-fetch-mode") == "navigate"
        && header("sec-fetch-dest") == "document";
    let valid = host
        .parse::<axum::http::uri::Authority>()
        .is_ok_and(|a| matches!(a.host(), "127.0.0.1" | "localhost") && !host.contains('@'));
    let mut r = if !valid {
        error(StatusCode::BAD_REQUEST, "Invalid host")
    } else if (header("sec-fetch-site") == "cross-site" && !nav)
        || (!origin.is_empty()
            && origin != format!("http://{host}")
            && origin != format!("https://{host}"))
        || (!matches!(*req.method(), Method::GET | Method::HEAD)
            && origin.is_empty()
            && header("x-media-search-client") != "cli")
    {
        error(StatusCode::FORBIDDEN, "Local requests only")
    } else {
        next.run(req).await
    };
    for (k, v) in [
        ("cache-control", "no-store"),
        ("x-content-type-options", "nosniff"),
        ("referrer-policy", "no-referrer"),
        (
            "content-security-policy",
            "default-src 'self'; img-src 'self' blob: data:; style-src 'self'; script-src 'self'; connect-src 'self'; frame-ancestors 'none'; object-src 'none'; base-uri 'none'",
        ),
    ] {
        r.headers_mut().insert(k, HeaderValue::from_static(v));
    }
    r
}
pub struct App {
    store: Mutex<Store>,
    model: Mutex<QueryModel>,
    idle: u64,
    permits: Arc<Semaphore>,
}
type Shared = Arc<App>;
pub fn canonical(s: &str) -> Result<String> {
    Ok(uuid::Uuid::parse_str(s)?
        .hyphenated()
        .to_string()
        .to_uppercase())
}
fn validate(p: &mut Value) -> Result<()> {
    ensure!(
        p.get("has_text").is_none()
            || matches!(strv(p, "has_text"), "" | "0" | "false" | "1" | "true")
    );
    let n = strv(p, "limit");
    let n = if n.is_empty() {
        60
    } else {
        n.parse::<usize>()?
    };
    ensure!((1..=200).contains(&n));
    p["limit"] = json!(n);
    for (k, max) in [("q", 512), ("person", 256), ("place", 256)] {
        ensure!(strv(p, k).chars().count() <= max)
    }
    for k in ["date_from", "date_to"] {
        let s = strv(p, k);
        if !s.is_empty() {
            ensure!(chrono::NaiveDate::parse_from_str(s, "%Y-%m-%d")?.to_string() == s)
        }
    }
    ensure!(strv(p, "date_to").is_empty() || strv(p, "date_from") <= strv(p, "date_to"));
    ensure!(matches!(strv(p, "media_type"), "" | "video" | "image"));
    Ok(())
}
fn handle(app: Shared, path: &str, mut p: Value) -> Result<Response> {
    let store = || app.store.lock().unwrap_or_else(|e| e.into_inner());
    let model = || app.model.lock().unwrap_or_else(|e| e.into_inner());
    match path {
        "/api/status" => {
            let mut v = store().status()?;
            v["device"] = json!(model::device_name());
            v["query_model_loaded"] = json!(model().loaded());
            v["query_model_idle_seconds"] = json!(app.idle);
            Ok(Json(v).into_response())
        }
        "/api/options" => {
            Ok(([("content-type", "application/json")], store().options()?).into_response())
        }
        "/api/search" => {
            let start = Instant::now();
            if validate(&mut p).is_err() {
                return Ok(error(
                    StatusCode::UNPROCESSABLE_ENTITY,
                    "Invalid search parameters",
                ));
            }
            let q = strv(&p, "q").trim();
            let vector = if q.is_empty() {
                None
            } else {
                Some(model().query(q)?)
            };
            let mut result = store().search(&p, vector.as_deref())?;
            result["elapsed_ms"] = json!((start.elapsed().as_secs_f64() * 10000.).round() / 10.);
            Ok(Json(result).into_response())
        }
        _ => {
            let mut parts = path.trim_start_matches("/api/assets/").split('/');
            let (Ok(u), op) = (canonical(parts.next().unwrap_or("")), parts.next()) else {
                return Ok(StatusCode::NOT_FOUND.into_response());
            };
            let mut db = store();
            let Ok(a) = db.asset(&u) else {
                return Ok(error(StatusCode::NOT_FOUND, "Unknown asset"));
            };
            let home = db.home.clone();
            let id = strv(&a, "uuid");
            match op {
                None => Ok(Json(public(&a)).into_response()),
                Some("transcript") if a["media_type"] == "video" => {
                    Ok(Json(video_store::transcript(db.video()?, &a)?).into_response())
                }
                Some("thumbnail" | "preview") => {
                    drop(db);
                    let data =
                        thumbnails::get(&home, &a, if op == Some("preview") { 2048 } else { 512 });
                    Ok(data
                        .map(|b| bytes(b, "image/jpeg"))
                        .unwrap_or_else(|_| StatusCode::NOT_FOUND.into_response()))
                }
                Some("frames") => {
                    let Ok(i) = parts.next().unwrap_or("").parse::<i64>() else {
                        return Ok(StatusCode::NOT_FOUND.into_response());
                    };
                    let Some(d) = db.video()? else {
                        return Ok(StatusCode::NOT_FOUND.into_response());
                    };
                    let Ok(name) = d.query_row(
                        "SELECT thumb FROM frames WHERE uuid=? AND id=?",
                        rusqlite::params![id, i],
                        |r| r.get::<_, String>(0),
                    ) else {
                        return Ok(StatusCode::NOT_FOUND.into_response());
                    };
                    let root = home.join("video-frames").join(id);
                    let f = root.join(name);
                    if root.is_symlink()
                        || f.is_symlink()
                        || f.parent() != Some(&root)
                        || !f.is_file()
                    {
                        return Ok(StatusCode::NOT_FOUND.into_response());
                    }
                    Ok(bytes(std::fs::read(f)?, "image/jpeg"))
                }
                Some("open") => {
                    drop(db);
                    let mut v = json!({"ok":true,"uuid":id});
                    if let Some(t) = p["t"].as_str() {
                        let Ok(t) = t.parse::<f64>() else {
                            return Ok(StatusCode::UNPROCESSABLE_ENTITY.into_response());
                        };
                        if !(0.0..=86400.).contains(&t) {
                            return Ok(StatusCode::UNPROCESSABLE_ENTITY.into_response());
                        }
                        if a["media_type"] == "video" {
                            v["scrub_to"] = json!(video_store::label(t))
                        }
                    }
                    fetch::open_in_photos(&home, id)?;
                    Ok(Json(v).into_response())
                }
                _ => Ok(StatusCode::NOT_FOUND.into_response()),
            }
        }
    }
}
async fn api(
    State(s): State<Shared>,
    uri: axum::http::Uri,
    Query(map): Query<std::collections::HashMap<String, String>>,
) -> Response {
    let permit = if uri.path().ends_with("/thumbnail") || uri.path().ends_with("/preview") {
        s.permits.clone().acquire_owned().await.ok()
    } else {
        None
    };
    tokio::task::spawn_blocking(move || {
        let _permit = permit;
        handle(s, uri.path(), json!(map))
    })
    .await
    .ok()
    .and_then(Result::ok)
    .unwrap_or_else(|| {
        error(
            StatusCode::SERVICE_UNAVAILABLE,
            "Local operation unavailable",
        )
    })
}
pub fn router(home: PathBuf, idle: u64) -> Router {
    let app = Arc::new(App {
        store: Mutex::new(Store::new(home)),
        model: Mutex::new(QueryModel::default()),
        idle,
        permits: Arc::new(Semaphore::new(4)),
    });
    let warm = app.clone();
    tokio::task::spawn_blocking(move || {
        let _ = warm
            .store
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .options();
    });
    let weak = Arc::downgrade(&app);
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(Duration::from_secs(idle.clamp(1, 30))).await;
            let Some(s) = weak.upgrade() else { break };
            if let Ok(mut m) = s.model.try_lock() {
                m.unload(idle)
            }
        }
    });
    let mut r = Router::new();
    for p in [
        "/api/status",
        "/api/options",
        "/api/search",
        "/api/assets/{uuid}",
        "/api/assets/{uuid}/thumbnail",
        "/api/assets/{uuid}/preview",
        "/api/assets/{uuid}/frames/{frame_id}",
        "/api/assets/{uuid}/transcript",
    ] {
        r = r.route(p, get(api))
    }
    r.route("/api/assets/{uuid}/open", post(api))
        .route("/", get(static_file))
        .route("/favicon.svg", get(static_file))
        .route("/static/{*path}", get(static_file))
        .layer(middleware::from_fn(secure))
        .with_state(app)
}
pub async fn serve(home: PathBuf, port: u16, idle: u64) -> Result<()> {
    ensure!(idle > 0);
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", port)).await?;
    axum::serve(listener, router(home, idle)).await?;
    Ok(())
}
