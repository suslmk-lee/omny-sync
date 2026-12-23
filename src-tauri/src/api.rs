//! Read-only local HTTP API, so other tools on this machine can use transcripts and summaries.
//!
//! Bound to 127.0.0.1 only. Every request needs `Authorization: Bearer <token>`: other local
//! programs and web pages can reach localhost too. The Host check stops DNS-rebinding pages.

use std::{sync::Arc, time::{Duration, UNIX_EPOCH}};

use axum::{
    extract::{Path as UrlPath, Query, Request, State},
    http::{header, StatusCode},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::get,
    Json, Router,
};
use serde::Deserialize;
use serde_json::{json, Value};
use time::{format_description::well_known::Rfc3339, OffsetDateTime};

use crate::{db::Db, files, models::SyncRule};

pub struct Ctx {
    pub db: Arc<Db>,
    pub token: String,
    pub version: String,
}

type Ctxs = State<Arc<Ctx>>;

fn error(status: StatusCode, code: &str, message: &str) -> Response {
    (status, Json(json!({ "error": { "code": code, "message": message } }))).into_response()
}

/// Compare without stopping at the first difference, so timing doesn't leak the token.
fn same(a: &str, b: &str) -> bool {
    a.len() == b.len() && a.bytes().zip(b.bytes()).fold(0, |acc, (x, y)| acc | (x ^ y)) == 0
}

async fn guard(State(ctx): Ctxs, req: Request, next: Next) -> Response {
    // Copied out in a block: a borrow of the request must not live across the await below.
    let (host, auth) = {
        let value = |name| req.headers().get(name).and_then(|v| v.to_str().ok()).unwrap_or_default().to_owned();
        (value(header::HOST), value(header::AUTHORIZATION))
    };
    let host = host.rsplit_once(':').map_or(host.as_str(), |(h, _)| h);
    if !matches!(host, "127.0.0.1" | "localhost") {
        return error(StatusCode::FORBIDDEN, "forbidden_host", "이 API는 127.0.0.1 또는 localhost 주소로만 호출할 수 있습니다");
    }
    if !auth.strip_prefix("Bearer ").is_some_and(|token| same(token.trim(), &ctx.token)) {
        return error(StatusCode::UNAUTHORIZED, "unauthorized", "Authorization: Bearer <토큰> 헤더가 필요합니다");
    }
    next.run(req).await
}

/// Recordings the API serves: audio files the app downloaded (so they have an id), from
/// every rule.
fn recordings(ctx: &Ctx) -> Result<(Vec<SyncRule>, Vec<files::Item>), Response> {
    let rules = ctx.db.rules().map_err(|e| error(StatusCode::INTERNAL_SERVER_ERROR, "internal", &format!("{e:#}")))?;
    let items = files::library(&ctx.db, &rules, None).into_iter().filter(|i| i.file.audio && i.id.is_some()).collect();
    Ok((rules, items))
}

fn describe(item: &files::Item) -> Value {
    json!({
        "id": item.id,
        "item_id": item.item_id,
        "source": { "rule_id": item.rule_id, "rule_name": item.rule_name },
        "title": item.title,
        "title_source": item.title.as_ref().map(|_| if item.title_edited { "user" } else { "ai" }),
        "filename": item.file.name,
        "path": item.file.path,
        "size": item.file.size,
        "modified": OffsetDateTime::from(UNIX_EPOCH + Duration::from_secs(item.file.modified)).format(&Rfc3339).ok(),
        "has_transcript": item.file.transcript,
        "has_summary": item.file.summary,
    })
}

#[derive(Deserialize)]
struct ListQuery {
    /// Case-insensitive match on title or filename.
    q: Option<String>,
    /// RFC 3339 time; only recordings modified at or after it.
    since: Option<String>,
}

async fn health(State(ctx): Ctxs) -> Json<Value> {
    Json(json!({ "status": "ok", "version": ctx.version }))
}

async fn list(State(ctx): Ctxs, Query(query): Query<ListQuery>) -> Response {
    let since = match query.since.as_deref().map(|s| OffsetDateTime::parse(s, &Rfc3339)) {
        Some(Err(_)) => return error(StatusCode::BAD_REQUEST, "invalid_since", "since는 RFC 3339 형식이어야 합니다 (예: 2026-12-23T00:00:00Z)"),
        Some(Ok(t)) => t.unix_timestamp().max(0) as u64,
        None => 0,
    };
    let q = query.q.unwrap_or_default().trim().to_lowercase();
    let (_, items) = match recordings(&ctx) {
        Ok(r) => r,
        Err(e) => return e,
    };
    let found: Vec<Value> = items
        .iter()
        .filter(|i| i.file.modified >= since)
        .filter(|i| q.is_empty() || i.file.name.to_lowercase().contains(&q) || i.title.as_ref().is_some_and(|t| t.to_lowercase().contains(&q)))
        .map(describe)
        .collect();
    Json(json!({ "recordings": found })).into_response()
}

/// Find one recording and read the texts that exist for it. `id` is the provider's file id
/// (as in v0.1.7) or the app's own `item_id`, which stays unique when two rules hold the same file.
fn load(ctx: &Ctx, id: &str) -> Result<(files::Item, Option<String>, Option<String>), Response> {
    let (rules, items) = recordings(ctx)?;
    let item = items
        .into_iter()
        .find(|i| i.id.as_deref() == Some(id) || i.item_id.is_some_and(|n| n.to_string() == id))
        .ok_or_else(|| error(StatusCode::NOT_FOUND, "not_found", "해당 ID의 녹음이 없습니다"))?;
    let root = rules.iter().find(|r| r.id == item.rule_id).map(|r| std::path::PathBuf::from(r.local_path.trim())).unwrap_or_default();
    let read = |has: bool, kind| has.then(|| files::read_text(&root, &item.file.path, kind).ok()).flatten();
    let (transcript, summary) = (read(item.file.transcript, "transcript"), read(item.file.summary, "summary"));
    Ok((item, transcript, summary))
}

async fn detail(State(ctx): Ctxs, UrlPath(id): UrlPath<String>) -> Response {
    match load(&ctx, &id) {
        Ok((item, transcript, summary)) => {
            let mut body = describe(&item);
            body["transcript"] = json!(transcript);
            body["summary"] = json!(summary);
            Json(body).into_response()
        }
        Err(e) => e,
    }
}

fn text(body: Option<String>, content_type: &'static str, missing: &str) -> Response {
    match body {
        Some(b) => ([(header::CONTENT_TYPE, content_type)], b).into_response(),
        None => error(StatusCode::NOT_FOUND, "not_ready", missing),
    }
}

async fn transcript(State(ctx): Ctxs, UrlPath(id): UrlPath<String>) -> Response {
    load(&ctx, &id).map_or_else(|e| e, |(_, t, _)| text(t, "text/plain; charset=utf-8", "이 녹음은 아직 전사되지 않았습니다"))
}

async fn summary(State(ctx): Ctxs, UrlPath(id): UrlPath<String>) -> Response {
    load(&ctx, &id).map_or_else(|e| e, |(_, _, s)| text(s, "text/markdown; charset=utf-8", "이 녹음은 아직 요약되지 않았습니다"))
}

pub fn router(ctx: Arc<Ctx>) -> Router {
    Router::new()
        .route("/v1/health", get(health))
        .route("/v1/recordings", get(list))
        .route("/v1/recordings/{id}", get(detail))
        .route("/v1/recordings/{id}/transcript", get(transcript))
        .route("/v1/recordings/{id}/summary", get(summary))
        .fallback(|| async { error(StatusCode::NOT_FOUND, "not_found", "없는 경로입니다") })
        .layer(middleware::from_fn_with_state(ctx.clone(), guard))
        .with_state(ctx)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::Download;

    #[tokio::test]
    async fn serves_recordings_only_to_authorized_local_callers() {
        let dir = std::env::temp_dir().join(format!("omni-sync-api-{}", std::process::id()));
        let root = dir.join("root");
        std::fs::create_dir_all(&root).unwrap();
        for (name, body) in [("a.m4a", "x"), ("a.m4a.txt", "전사 내용"), ("a.m4a.summary.md", "**요약**"), ("b.m4a", "x"), ("stray.m4a", "x")] {
            std::fs::write(root.join(name), body).unwrap();
        }
        let db = Arc::new(Db::open(&dir.join("test.db")).unwrap());
        let rule = db.save_rule(&SyncRule { name: "회의".into(), local_path: root.to_string_lossy().into_owned(), ..Default::default() }).unwrap();
        for (id, name) in [("idA", "a.m4a"), ("idB", "b.m4a")] {
            db.record_download(rule, id, &Download { md5: None, modified_time: "t".into(), local_path: root.join(name).to_string_lossy().into_owned() }).unwrap();
        }
        db.set_title_ai(&root.join("a.m4a"), Some("주간 회의")).unwrap();

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}/v1", listener.local_addr().unwrap());
        let ctx = Arc::new(Ctx { db, token: "secret".into(), version: "9.9.9".into() });
        tokio::spawn(async move { axum::serve(listener, router(ctx)).await });

        let http = reqwest::Client::new();
        let get = |path: &str, token: &str| http.get(format!("{base}{path}")).bearer_auth(token).send();

        assert_eq!(http.get(format!("{base}/health")).send().await.unwrap().status(), 401);
        assert_eq!(get("/recordings", "wrong").await.unwrap().status(), 401);
        assert_eq!(http.get(format!("{base}/health")).bearer_auth("secret").header("Host", "evil.example").send().await.unwrap().status(), 403);
        assert_eq!(get("/health", "secret").await.unwrap().json::<Value>().await.unwrap()["version"], "9.9.9");

        let list: Value = get("/recordings", "secret").await.unwrap().json().await.unwrap();
        let mut ids: Vec<_> = list["recordings"].as_array().unwrap().iter().map(|r| r["id"].as_str().unwrap()).collect();
        ids.sort();
        assert_eq!(ids, ["idA", "idB"]); // stray.m4a was not downloaded by the app
        let found: Value = get("/recordings?q=회의", "secret").await.unwrap().json().await.unwrap();
        assert_eq!(found["recordings"].as_array().unwrap().len(), 1);
        assert_eq!(get("/recordings?since=2999-01-01T00:00:00Z", "secret").await.unwrap().json::<Value>().await.unwrap()["recordings"].as_array().unwrap().len(), 0);
        assert_eq!(get("/recordings?since=yesterday", "secret").await.unwrap().status(), 400);

        let a: Value = get("/recordings/idA", "secret").await.unwrap().json().await.unwrap();
        assert_eq!((a["title"].as_str(), a["title_source"].as_str(), a["transcript"].as_str(), a["summary"].as_str()), (Some("주간 회의"), Some("ai"), Some("전사 내용"), Some("**요약**")));
        assert_eq!(a["source"]["rule_name"], "회의");
        // The app's own id works as well as the provider's.
        let by_item: Value = get(&format!("/recordings/{}", a["item_id"]), "secret").await.unwrap().json().await.unwrap();
        assert_eq!(by_item["id"], "idA");
        assert_eq!(get("/recordings/idA/transcript", "secret").await.unwrap().text().await.unwrap(), "전사 내용");
        assert_eq!(get("/recordings/idA/summary", "secret").await.unwrap().text().await.unwrap(), "**요약**");
        assert_eq!(get("/recordings/idB/transcript", "secret").await.unwrap().status(), 404);
        assert_eq!(get("/recordings/nope", "secret").await.unwrap().status(), 404);
        assert_eq!(get("/nothing", "secret").await.unwrap().status(), 404);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
