//! Sending a recording's title and summary somewhere else: a Slack channel, an email inbox,
//! or a Mate server (which files the recording under the right project).

use std::time::Duration;

use lettre::{
    message::{header::ContentType, Attachment, Mailbox, MultiPart, SinglePart},
    transport::smtp::authentication::Credentials,
    AsyncSmtpTransport, AsyncTransport, Tokio1Executor,
};
use serde::{Deserialize, Serialize};

/// A destination's settings, stored as JSON. Nothing secret: the webhook URL and the SMTP
/// password are in the OS keychain.
#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    /// Rules whose recordings go here; empty = every rule.
    pub rule_ids: Vec<i64>,
    /// Send as soon as a summary is ready. Off = wait for the user to approve each one.
    pub auto: bool,
    /// Add the full transcript. Off by default: summaries are what people forward.
    pub include_transcript: bool,
    /// A test send succeeded with these settings; required before `auto` can be switched on.
    pub tested: bool,
    /// Mate only: the server's address.
    pub url: String,
    // Email only.
    pub host: String,
    pub port: u16,
    pub username: String,
    pub from: String,
    pub to: Vec<String>,
}

impl Config {
    pub fn parse(json: &str) -> Self {
        serde_json::from_str(json).unwrap_or_default()
    }
    pub fn covers(&self, rule_id: i64) -> bool {
        self.rule_ids.is_empty() || self.rule_ids.contains(&rule_id)
    }
}

/// What gets sent about one recording.
pub struct Message {
    pub title: String,
    pub rule_name: String,
    pub filename: String,
    /// Markdown, as NotebookLM wrote it.
    pub summary: String,
    pub transcript: Option<String>,
    /// The app's id for the download; destinations that deduplicate key on it.
    pub item_id: Option<i64>,
    /// RFC 3339, when the source says the recording was last modified.
    pub recorded_at: Option<String>,
}

pub struct SendError {
    /// Trying again won't help (bad address, revoked webhook, wrong password).
    pub permanent: bool,
    pub message: String,
}

impl SendError {
    fn permanent(message: impl Into<String>) -> Self {
        Self { permanent: true, message: message.into() }
    }
    fn transient(message: impl Into<String>) -> Self {
        Self { permanent: false, message: message.into() }
    }
}

/// Slack rejects messages over 40,000 characters; stay well under.
const SLACK_LIMIT: usize = 35_000;

fn truncate(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_owned();
    }
    let cut: String = text.chars().take(max).collect();
    format!("{cut}\n… (이하 생략)")
}

/// Markdown lines as (heading?, bullet indent?, text) for the two renderers below.
fn lines(markdown: &str) -> impl Iterator<Item = (bool, Option<usize>, &str)> {
    markdown.lines().map(|line| {
        let trimmed = line.trim_start();
        let indent = line.len() - trimmed.len();
        if let Some(h) = trimmed.strip_prefix('#') {
            (true, None, h.trim_start_matches('#').trim())
        } else if let Some(b) = trimmed.strip_prefix("* ").or_else(|| trimmed.strip_prefix("- ")) {
            (false, Some(indent), b.trim())
        } else {
            (false, None, trimmed)
        }
    })
}

/// `**bold**` → the given open/close markers.
fn bold(text: &str, open: &str, close: &str) -> String {
    let mut out = String::new();
    for (i, part) in text.split("**").enumerate() {
        if i > 0 {
            out.push_str(if i % 2 == 1 { open } else { close });
        }
        out.push_str(part);
    }
    out
}

/// Slack's own markup: escape its three special characters, then translate Markdown.
fn slack_markup(markdown: &str) -> String {
    let escaped = markdown.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;");
    lines(&escaped)
        .map(|(heading, bullet, text)| match (heading, bullet) {
            (true, _) => format!("*{}*", text.replace("**", "")),
            (_, Some(indent)) => format!("{}• {}", " ".repeat(indent), bold(text, "*", "*")),
            _ => bold(text, "*", "*"),
        })
        .collect::<Vec<_>>()
        .join("\n")
}

pub fn slack_text(msg: &Message) -> String {
    let escape = |s: &str| s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;");
    let mut text = format!("*{}*\n{} · {}\n\n{}", escape(&msg.title), escape(&msg.rule_name), escape(&msg.filename), slack_markup(msg.summary.trim()));
    if let Some(t) = &msg.transcript {
        text.push_str("\n\n*전사문*\n");
        text.push_str(&escape(t.trim()));
    }
    truncate(&text, SLACK_LIMIT)
}

fn html_escape(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

/// (subject, plain text, HTML) for an email.
pub fn email_parts(msg: &Message) -> (String, String, String) {
    let subject = format!("[OmniSync] {}", msg.title.replace(['\r', '\n'], " "));
    let plain = format!("{}\n{} · {}\n\n{}\n", msg.title, msg.rule_name, msg.filename, msg.summary.trim());
    let body: String = lines(&html_escape(msg.summary.trim()))
        .map(|(heading, bullet, text)| match (heading, bullet) {
            (true, _) => format!("<p><strong>{}</strong></p>", text.replace("**", "")),
            (_, Some(indent)) => format!("<div style=\"margin-left:{}px\">• {}</div>", 8 + indent * 8, bold(text, "<strong>", "</strong>")),
            _ if text.is_empty() => String::new(),
            _ => format!("<p>{}</p>", bold(text, "<strong>", "</strong>")),
        })
        .collect();
    let html = format!(
        "<div style=\"font-family:-apple-system,'Apple SD Gothic Neo',sans-serif;font-size:14px;line-height:1.6;color:#1e293b\"><h2 style=\"margin:0 0 4px;font-size:18px\">{}</h2><p style=\"margin:0 0 16px;color:#64748b;font-size:12px\">{} · {}</p>{body}</div>",
        html_escape(&msg.title),
        html_escape(&msg.rule_name),
        html_escape(&msg.filename)
    );
    (subject, plain, html)
}

/// Mate takes the request body whole; over this it answers "too large".
const MATE_LIMIT: usize = 4 * 1024 * 1024;

fn mate_body(msg: &Message) -> Result<serde_json::Value, SendError> {
    let id = msg.item_id.ok_or_else(|| SendError::permanent("앱이 내려받은 녹음만 Mate로 보낼 수 있습니다"))?;
    Ok(serde_json::json!({
        "id": id.to_string(),
        "title": msg.title,
        "recorded_at": msg.recorded_at,
        "summary": msg.summary,
        "transcript": msg.transcript.as_deref().unwrap_or_default(),
    }))
}

/// Turn Mate's answer into a line for the delivery record.
fn mate_note(answer: &serde_json::Value) -> String {
    let project = answer["project"].as_str().filter(|p| !p.is_empty());
    let prob = answer["prob"].as_f64().map(|p| format!(" ({:.0}%)", p * 100.0)).unwrap_or_default();
    let filed = match (answer["status"].as_str(), project) {
        (Some("auto"), Some(p)) => format!("프로젝트 '{p}'에 넣음{prob}"),
        (Some("suggested"), Some(p)) => format!("프로젝트 '{p}' 제안됨{prob}"),
        (Some("none"), _) => "맞는 프로젝트를 찾지 못함".to_owned(),
        (status, _) => format!("받음 ({})", status.unwrap_or("상태 없음")),
    };
    if answer["duplicate"] == true { format!("{filed} · 이미 받은 녹음") } else { filed }
}

fn mate_url(config: &Config, path: &str) -> String {
    format!("{}{path}", config.url.trim().trim_end_matches('/'))
}

/// What the user will see before approving: the text as it will be sent.
pub fn preview(kind: &str, msg: &Message) -> String {
    match kind {
        "slack" => slack_text(msg),
        "mate" => format!(
            "제목: {}\n녹음 시각: {}\n전사 전문: {}자 (함께 전송)\n\n{}",
            msg.title,
            msg.recorded_at.as_deref().unwrap_or("알 수 없음"),
            msg.transcript.as_deref().map_or(0, |t| t.chars().count()),
            msg.summary.trim()
        ),
        _ => {
            let (subject, plain, _) = email_parts(msg);
            let attachment = if msg.transcript.is_some() { "\n[첨부] 전사문.txt" } else { "" };
            format!("제목: {subject}\n\n{plain}{attachment}")
        }
    }
}

/// Check settings before they are saved, so mistakes surface in the form and not at send time.
pub fn validate(kind: &str, config: &Config, secret: Option<&str>) -> Result<(), String> {
    match kind {
        "slack" => match secret {
            // Only Slack's own webhook host: a typo or a pasted look-alike must not receive recordings.
            Some(url) if !url.starts_with("https://hooks.slack.com/") => Err("Slack Incoming Webhook 주소는 https://hooks.slack.com/ 으로 시작해야 합니다".into()),
            _ => Ok(()),
        },
        "email" => {
            if config.host.trim().is_empty() || config.port == 0 {
                return Err("SMTP 서버 주소와 포트를 입력해 주세요".into());
            }
            config.from.parse::<Mailbox>().map_err(|_| "보내는 사람 주소가 올바르지 않습니다".to_string())?;
            if config.to.is_empty() {
                return Err("받는 사람을 한 명 이상 입력해 주세요".into());
            }
            for to in &config.to {
                to.parse::<Mailbox>().map_err(|_| format!("받는 사람 주소가 올바르지 않습니다: {to}"))?;
            }
            Ok(())
        }
        "mate" => {
            let url = config.url.trim();
            // Plain http only for a server on this machine: the token and transcripts travel in the request.
            let parsed = reqwest::Url::parse(url).map_err(|_| "Mate 서버 주소가 올바르지 않습니다")?;
            let local = parsed.scheme() == "http" && matches!(parsed.host_str(), Some("localhost" | "127.0.0.1"));
            if parsed.scheme() != "https" && !local {
                return Err("Mate 서버 주소는 https:// 로 시작해야 합니다".into());
            }
            match secret {
                Some(token) if !token.starts_with("qmr_") => Err("Mate 개인 API 토큰은 qmr_ 로 시작합니다".into()),
                _ => Ok(()),
            }
        }
        other => Err(format!("지원하지 않는 전송 대상: {other}")),
    }
}

/// Classify a Mate response the way its API promises: 400/401/403 (and a wrong address)
/// won't get better by retrying; timeouts, rate limits and server errors might.
fn mate_error(status: reqwest::StatusCode, body: &str) -> SendError {
    let message = format!("Mate 응답 {status}: {}", body.chars().take(200).collect::<String>());
    if status.is_server_error() || matches!(status.as_u16(), 408 | 429) { SendError::transient(message) } else { SendError::permanent(message) }
}

async fn send_mate(http: &reqwest::Client, config: &Config, token: &str, msg: &Message) -> Result<Option<String>, SendError> {
    let body = serde_json::to_vec(&mate_body(msg)?).map_err(|e| SendError::permanent(e.to_string()))?;
    if body.len() > MATE_LIMIT {
        return Err(SendError::permanent(format!("전사문이 너무 길어 보낼 수 없습니다 ({:.1}MB, 한도 4MB)", body.len() as f64 / 1048576.0)));
    }
    let res = http
        .post(mate_url(config, "/meetings/import"))
        .bearer_auth(token)
        .header(reqwest::header::CONTENT_TYPE, "application/json")
        // The server answers after it has decided on a project, which can take a while.
        .timeout(Duration::from_secs(90))
        .body(body)
        .send()
        .await
        .map_err(|e| SendError::transient(format!("Mate 서버에 연결하지 못했습니다: {}", why(e))))?;
    let status = res.status();
    let text = res.text().await.unwrap_or_default();
    if !status.is_success() {
        return Err(mate_error(status, &text));
    }
    Ok(serde_json::from_str::<serde_json::Value>(&text).ok().map(|answer| mate_note(&answer)))
}

/// Check a destination without sending anything real where that is possible.
pub async fn test(http: &reqwest::Client, kind: &str, config: &Config, secret: &str, sample: &Message) -> Result<(), SendError> {
    if kind != "mate" {
        return send(http, kind, config, secret, sample).await.map(|_| ());
    }
    // Mate would file a sample as a real recording, so only the token is checked.
    let res = http
        .get(mate_url(config, "/me"))
        .bearer_auth(secret)
        .timeout(Duration::from_secs(30))
        .send()
        .await
        .map_err(|e| SendError::transient(format!("Mate 서버에 연결하지 못했습니다: {}", why(e))))?;
    let status = res.status();
    if status.is_success() { Ok(()) } else { Err(mate_error(status, &res.text().await.unwrap_or_default())) }
}

/// Why a request never got an answer, without the address: a Slack webhook URL is a secret
/// and this text ends up in the delivery record and the activity log.
fn why(e: reqwest::Error) -> String {
    if e.is_timeout() {
        "응답 시간이 초과되었습니다".into()
    } else if e.is_connect() {
        "인터넷 연결을 확인해 주세요".into()
    } else {
        e.without_url().to_string()
    }
}

async fn send_slack(http: &reqwest::Client, webhook: &str, msg: &Message) -> Result<(), SendError> {
    let res = http
        .post(webhook)
        .timeout(Duration::from_secs(30))
        .json(&serde_json::json!({ "text": slack_text(msg) }))
        .send()
        .await
        .map_err(|e| SendError::transient(format!("Slack에 연결하지 못했습니다: {}", why(e))))?;
    let status = res.status();
    if status.is_success() {
        return Ok(());
    }
    let body: String = res.text().await.unwrap_or_default().chars().take(200).collect();
    let message = format!("Slack 응답 {status}: {body}");
    // 429 and server errors pass; anything else (revoked webhook, archived channel) needs the user.
    if status.as_u16() == 429 || status.is_server_error() {
        Err(SendError::transient(message))
    } else {
        Err(SendError::permanent(message))
    }
}

async fn send_email(config: &Config, password: &str, msg: &Message) -> Result<(), SendError> {
    let bad = |what: &str| SendError::permanent(format!("{what} 주소가 올바르지 않습니다"));
    let (subject, plain, html) = email_parts(msg);
    let mut builder = lettre::Message::builder().from(config.from.parse().map_err(|_| bad("보내는 사람"))?).subject(subject);
    for to in &config.to {
        builder = builder.to(to.parse().map_err(|_| bad("받는 사람"))?);
    }
    let body = MultiPart::alternative().singlepart(SinglePart::plain(plain)).singlepart(SinglePart::html(html));
    let email = match &msg.transcript {
        Some(t) => builder.multipart(MultiPart::mixed().multipart(body).singlepart(Attachment::new("전사문.txt".into()).body(t.clone(), ContentType::TEXT_PLAIN))),
        None => builder.multipart(body),
    }
    .map_err(|e| SendError::permanent(format!("메일을 만들지 못했습니다: {e}")))?;

    let host = config.host.trim();
    // 465 speaks TLS from the first byte; everything else upgrades with STARTTLS.
    let transport = if config.port == 465 { AsyncSmtpTransport::<Tokio1Executor>::relay(host) } else { AsyncSmtpTransport::<Tokio1Executor>::starttls_relay(host) }
        .map_err(|e| SendError::permanent(format!("SMTP 서버 주소가 올바르지 않습니다: {e}")))?
        .port(config.port)
        .timeout(Some(Duration::from_secs(30)));
    let transport = if config.username.trim().is_empty() { transport } else { transport.credentials(Credentials::new(config.username.trim().into(), password.into())) };
    transport.build().send(email).await.map(|_| ()).map_err(|e| SendError { permanent: e.is_permanent(), message: format!("메일을 보내지 못했습니다: {e}") })
}

/// Send `msg`; on success, whatever the destination had to say about it.
pub async fn send(http: &reqwest::Client, kind: &str, config: &Config, secret: &str, msg: &Message) -> Result<Option<String>, SendError> {
    match kind {
        "slack" => send_slack(http, secret, msg).await.map(|()| None),
        "email" => send_email(config, secret, msg).await.map(|()| None),
        "mate" => send_mate(http, config, secret, msg).await,
        other => Err(SendError::permanent(format!("지원하지 않는 전송 대상: {other}"))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn message(transcript: Option<&str>) -> Message {
        Message {
            title: "주간 회의 <A&B>".into(),
            rule_name: "회의 녹음".into(),
            filename: "음성 1.m4a".into(),
            summary: "**한 줄 요약**\n일정을 정했습니다.\n\n## 핵심 내용\n* **출시**: 금요일 <확정>\n  - 세부 항목".into(),
            transcript: transcript.map(Into::into),
            item_id: Some(42),
            recorded_at: Some("2026-12-23T01:02:03Z".into()),
        }
    }

    #[test]
    fn slack_text_uses_slack_markup_and_escapes() {
        let text = slack_text(&message(None));
        assert!(text.starts_with("*주간 회의 &lt;A&amp;B&gt;*\n회의 녹음 · 음성 1.m4a\n\n*한 줄 요약*\n일정을 정했습니다."));
        assert!(text.contains("\n*핵심 내용*\n• *출시*: 금요일 &lt;확정&gt;\n  • 세부 항목"));
        assert!(!text.contains("전사문"));
        assert!(slack_text(&message(Some("안녕하세요"))).ends_with("\n\n*전사문*\n안녕하세요"));
        let long = slack_text(&message(Some(&"가".repeat(50_000))));
        assert!(long.chars().count() < 40_000 && long.ends_with("(이하 생략)"));
    }

    #[test]
    fn email_has_subject_plain_and_html() {
        let (subject, plain, html) = email_parts(&Message { title: "제목\r\nBcc: x@y.z".into(), ..message(None) });
        assert_eq!(subject, "[OmniSync] 제목  Bcc: x@y.z"); // no header injection through the title
        assert!(plain.contains("일정을 정했습니다."));
        let (_, _, html2) = email_parts(&message(None));
        assert!(html2.contains("<h2 style=\"margin:0 0 4px;font-size:18px\">주간 회의 &lt;A&amp;B&gt;</h2>"));
        assert!(html2.contains("<p><strong>핵심 내용</strong></p>") && html2.contains("• <strong>출시</strong>: 금요일 &lt;확정&gt;"));
        assert!(!html.is_empty());
        assert!(preview("email", &message(Some("t"))).ends_with("[첨부] 전사문.txt"));
    }

    /// Against a local stand-in for Slack: success, and which failures are worth retrying.
    #[tokio::test]
    async fn slack_responses_are_classified() {
        use axum::{http::StatusCode, routing::post, Json, Router};
        let app = Router::new()
            .route("/ok", post(|Json(body): Json<serde_json::Value>| async move { if body["text"].as_str().is_some_and(|t| t.contains("주간 회의")) { (StatusCode::OK, "ok") } else { (StatusCode::BAD_REQUEST, "no_text") } }))
            .route("/gone", post(|| async { (StatusCode::NOT_FOUND, "no_service") }))
            .route("/busy", post(|| async { (StatusCode::TOO_MANY_REQUESTS, "rate_limited") }))
            .route("/down", post(|| async { StatusCode::BAD_GATEWAY }));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await });

        let http = reqwest::Client::new();
        let msg = message(None);
        assert!(send_slack(&http, &format!("{base}/ok"), &msg).await.is_ok());
        let gone = send_slack(&http, &format!("{base}/gone"), &msg).await.err().unwrap();
        assert!(gone.permanent && gone.message.contains("no_service"));
        assert!(!send_slack(&http, &format!("{base}/busy"), &msg).await.err().unwrap().permanent);
        assert!(!send_slack(&http, &format!("{base}/down"), &msg).await.err().unwrap().permanent);
        assert!(!send_slack(&http, "http://127.0.0.1:9/none", &msg).await.err().unwrap().permanent); // nothing listening
    }

    /// Against a local stand-in for a Mate server: the request it gets, and how each kind
    /// of answer is recorded.
    #[tokio::test]
    async fn mate_requests_and_responses() {
        use axum::{extract::State, http::{HeaderMap, StatusCode}, routing::{get, post}, Json, Router};
        use std::sync::{Arc, Mutex};
        type Seen = Arc<Mutex<Vec<serde_json::Value>>>;
        let seen: Seen = Default::default();
        let authorized = |h: &HeaderMap| h.get("authorization").and_then(|v| v.to_str().ok()) == Some("Bearer qmr_good");
        let import = move |State(seen): State<Seen>, headers: HeaderMap, Json(body): Json<serde_json::Value>| async move {
            if !authorized(&headers) {
                return (StatusCode::UNAUTHORIZED, Json(serde_json::json!({ "error": "bad token" })));
            }
            let duplicate = seen.lock().unwrap().iter().any(|b| b["id"] == body["id"]);
            seen.lock().unwrap().push(body);
            let mut answer = serde_json::json!({ "status": "auto", "project": "출시 준비", "prob": 0.93 });
            if duplicate {
                answer["duplicate"] = true.into();
            }
            (StatusCode::OK, Json(answer))
        };
        let app = Router::new()
            .route("/ok/meetings/import", post(import))
            .route("/ok/me", get(move |headers: HeaderMap| async move { if authorized(&headers) { StatusCode::OK } else { StatusCode::UNAUTHORIZED } }))
            .route("/down/meetings/import", post(|| async { StatusCode::SERVICE_UNAVAILABLE }))
            .route("/bad/meetings/import", post(|| async { (StatusCode::BAD_REQUEST, "missing title") }))
            .with_state(seen.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await });

        let http = reqwest::Client::new();
        let at = |path: &str| Config { url: format!("{base}/{path}/"), ..Default::default() }; // trailing slash is tolerated
        let msg = message(Some("전사 전문"));

        assert_eq!(send(&http, "mate", &at("ok"), "qmr_good", &msg).await.ok().unwrap().as_deref(), Some("프로젝트 '출시 준비'에 넣음 (93%)"));
        let got = seen.lock().unwrap()[0].clone();
        assert_eq!(got, serde_json::json!({ "id": "42", "title": "주간 회의 <A&B>", "recorded_at": "2026-12-23T01:02:03Z", "summary": msg.summary, "transcript": "전사 전문" }));
        // Sending again is safe: the server says it already has it, and that counts as success.
        assert_eq!(send(&http, "mate", &at("ok"), "qmr_good", &msg).await.ok().unwrap().as_deref(), Some("프로젝트 '출시 준비'에 넣음 (93%) · 이미 받은 녹음"));

        assert!(send(&http, "mate", &at("ok"), "qmr_wrong", &msg).await.err().unwrap().permanent);
        assert!(send(&http, "mate", &at("bad"), "qmr_good", &msg).await.err().unwrap().permanent);
        assert!(!send(&http, "mate", &at("down"), "qmr_good", &msg).await.err().unwrap().permanent);
        assert!(!send(&http, "mate", &Config { url: "http://127.0.0.1:9".into(), ..Default::default() }, "qmr_good", &msg).await.err().unwrap().permanent);
        // A file the app didn't download has no id to deduplicate on, and nothing is sent.
        assert!(send(&http, "mate", &at("ok"), "qmr_good", &Message { item_id: None, ..message(None) }).await.err().unwrap().permanent);
        let huge = Message { transcript: Some("가".repeat(2_000_000)), ..message(None) };
        assert!(send(&http, "mate", &at("ok"), "qmr_good", &huge).await.err().unwrap().message.contains("4MB"));
        assert_eq!(seen.lock().unwrap().len(), 2);

        // The test button only checks the token: nothing new arrives at the server.
        assert!(test(&http, "mate", &at("ok"), "qmr_good", &msg).await.is_ok());
        assert!(test(&http, "mate", &at("ok"), "qmr_wrong", &msg).await.err().unwrap().permanent);
        assert_eq!(seen.lock().unwrap().len(), 2);

        assert_eq!(mate_note(&serde_json::json!({ "status": "suggested", "project": "A", "prob": 0.5 })), "프로젝트 'A' 제안됨 (50%)");
        assert_eq!(mate_note(&serde_json::json!({ "status": "none" })), "맞는 프로젝트를 찾지 못함");
    }

    #[test]
    fn settings_are_validated() {
        let ok = Config { host: "smtp.example.com".into(), port: 587, from: "me@example.com".into(), to: vec!["you@example.com".into()], ..Default::default() };
        assert!(validate("email", &ok, None).is_ok());
        assert!(validate("email", &Config { to: vec!["not-an-address".into()], ..ok.clone() }, None).is_err());
        assert!(validate("email", &Config { to: vec![], ..ok.clone() }, None).is_err());
        assert!(validate("email", &Config { host: " ".into(), ..ok }, None).is_err());
        assert!(validate("slack", &Config::default(), Some("https://hooks.slack.com/services/T/B/x")).is_ok());
        assert!(validate("slack", &Config::default(), Some("https://hooks.slack.com.evil.example/x")).is_err());
        assert!(validate("slack", &Config::default(), Some("http://hooks.slack.com/services/x")).is_err());
        assert!(validate("slack", &Config::default(), None).is_ok()); // keeping the stored one
        let mate = |url: &str| Config { url: url.into(), ..Default::default() };
        assert!(validate("mate", &mate("https://mate.example.com"), Some("qmr_abc")).is_ok());
        assert!(validate("mate", &mate("http://localhost:8080"), Some("qmr_abc")).is_ok());
        assert!(validate("mate", &mate("http://localhost.evil.example"), Some("qmr_abc")).is_err());
        assert!(validate("mate", &mate("http://localhost:8080"), Some("qmr_abc")).is_ok());
        assert!(validate("mate", &mate("http://mate.example.com"), Some("qmr_abc")).is_err()); // token over plain http
        assert!(validate("mate", &mate("https://mate.example.com"), Some("ghp_abc")).is_err());
        assert!(validate("mate", &mate(""), None).is_err());
        assert!(Config { rule_ids: vec![], ..Default::default() }.covers(7) && !Config { rule_ids: vec![1], ..Default::default() }.covers(7));
    }
}
