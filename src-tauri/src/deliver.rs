//! Sending a recording's title and summary somewhere else: a Slack channel or an email inbox.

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

/// What the user will see before approving: the text as it will be sent.
pub fn preview(kind: &str, msg: &Message) -> String {
    match kind {
        "slack" => slack_text(msg),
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
        other => Err(format!("지원하지 않는 전송 대상: {other}")),
    }
}

async fn send_slack(http: &reqwest::Client, webhook: &str, msg: &Message) -> Result<(), SendError> {
    let res = http
        .post(webhook)
        .timeout(Duration::from_secs(30))
        .json(&serde_json::json!({ "text": slack_text(msg) }))
        .send()
        .await
        .map_err(|e| SendError::transient(format!("Slack에 연결하지 못했습니다: {e}")))?;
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

pub async fn send(http: &reqwest::Client, kind: &str, config: &Config, secret: &str, msg: &Message) -> Result<(), SendError> {
    match kind {
        "slack" => send_slack(http, secret, msg).await,
        "email" => send_email(config, secret, msg).await,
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
        assert!(Config { rule_ids: vec![], ..Default::default() }.covers(7) && !Config { rule_ids: vec![1], ..Default::default() }.covers(7));
    }
}
