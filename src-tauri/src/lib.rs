mod api;
mod connectors;
mod core;
mod db;
mod files;
mod models;

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
    time::{Duration, Instant},
};

use connectors::{AccountInfo, Provider, StorageConnector};
use serde::Serialize;
use tauri::{
    menu::{Menu, MenuItem},
    tray::TrayIconBuilder,
    AppHandle, Emitter, Manager, State, WindowEvent,
};

use crate::core::{
    sync::{self, Event, Summary},
    transcribe,
};
use models::{SyncRule, DEFAULT_SUMMARY_PROMPT};

struct AppState {
    db: Arc<db::Db>,
    /// One connector per account, created on first use.
    connectors: Mutex<HashMap<i64, Arc<dyn StorageConnector>>>,
    /// True while a sync or a NotebookLM job runs; they never overlap.
    syncing: AtomicBool,
    /// The recording NotebookLM is working on right now.
    working: Mutex<Option<PathBuf>>,
    /// Stops the local API server when sent (or dropped).
    api_stop: Mutex<Option<tokio::sync::oneshot::Sender<()>>>,
    /// Why the API server is not running although it is switched on.
    api_error: Mutex<Option<String>>,
    /// The newer release found by the last check, kept so "install" needs no second lookup.
    update: tokio::sync::Mutex<Option<tauri_plugin_updater::Update>>,
    /// Tray menu entry whose label follows the update state.
    update_item: MenuItem<tauri::Wry>,
}

fn err(e: impl std::fmt::Display) -> String {
    format!("{e:#}")
}

/// Record something the user may want to know: in the activity log, on stdout, and live in the window.
fn log(app: &AppHandle, level: &str, message: String) {
    match level {
        "error" => tracing::error!("{message}"),
        _ => tracing::info!("{message}"),
    }
    let _ = app.state::<AppState>().db.add_activity(level, &message);
    let _ = app.emit("log", serde_json::json!({ "level": level, "message": message }));
}

// ---- Accounts and rules ----------------------------------------------------------------

/// The connector for an account, created the first time it is needed.
fn connector(state: &AppState, account_id: i64) -> anyhow::Result<Arc<dyn StorageConnector>> {
    let mut connectors = state.connectors.lock().unwrap();
    if let Some(c) = connectors.get(&account_id) {
        return Ok(c.clone());
    }
    let account = state.db.account(account_id)?;
    let created = connectors::create(&account.provider, account.id).ok_or_else(|| anyhow::anyhow!("지원하지 않는 저장소: {}", account.provider))?;
    connectors.insert(account_id, created.clone());
    Ok(created)
}

#[derive(Serialize)]
struct AccountView {
    #[serde(flatten)]
    account: db::Account,
    #[serde(flatten)]
    info: AccountInfo,
    /// Rules reading from this account.
    rules: usize,
}

#[derive(Serialize)]
struct Overview {
    syncing: bool,
    providers: Vec<Provider>,
    accounts: Vec<AccountView>,
    rules: Vec<SyncRule>,
}

/// Everything the window needs to draw sources and rules.
#[tauri::command]
fn get_overview(state: State<AppState>) -> Result<Overview, String> {
    // The window's first call: seeing this in the log means the UI loaded and can reach us.
    static READY: std::sync::Once = std::sync::Once::new();
    READY.call_once(|| tracing::info!("창 준비됨"));
    let rules = state.db.rules().map_err(err)?;
    let accounts = state
        .db
        .accounts()
        .map_err(err)?
        .into_iter()
        .map(|account| AccountView {
            info: connector(&state, account.id).map(|c| c.info()).unwrap_or_default(),
            rules: rules.iter().filter(|r| r.account_id == account.id).count(),
            account,
        })
        .collect();
    Ok(Overview { syncing: state.syncing.load(Ordering::SeqCst), providers: connectors::providers(), accounts, rules })
}

#[tauri::command]
fn add_account(state: State<AppState>, provider: String) -> Result<i64, String> {
    let known = connectors::providers().into_iter().find(|p| p.id == provider && p.available).ok_or("아직 지원하지 않는 저장소입니다")?;
    state.db.add_account(known.id, known.name).map_err(err)
}

/// Save the connection form and run the provider's sign-in.
#[tauri::command]
async fn connect_account(app: AppHandle, state: State<'_, AppState>, id: i64, fields: HashMap<String, String>) -> Result<(), String> {
    let conn = connector(&state, id).map_err(err)?;
    let name = state.db.account(id).map_err(err)?.label;
    conn.configure(&fields).map_err(err)?;
    let res = conn.authenticate().await.map_err(err);
    match &res {
        Ok(()) => log(&app, "info", format!("{name} 계정 연결됨")),
        Err(e) => log(&app, "error", format!("{name} 연결 실패 :: {e}")),
    }
    res
}

#[tauri::command]
async fn disconnect_account(app: AppHandle, state: State<'_, AppState>, id: i64) -> Result<(), String> {
    connector(&state, id).map_err(err)?.sign_out().await.map_err(err)?;
    log(&app, "info", format!("{} 계정 연결 해제", state.db.account(id).map_err(err)?.label));
    Ok(())
}

/// Remove an account that no rule uses any more, along with its stored credentials.
#[tauri::command]
async fn delete_account(state: State<'_, AppState>, id: i64) -> Result<(), String> {
    if state.db.rules().map_err(err)?.iter().any(|r| r.account_id == id) {
        return Err("이 계정을 쓰는 동기화 규칙이 있습니다. 규칙을 먼저 지우거나 다른 계정으로 바꿔 주세요.".into());
    }
    if let Ok(conn) = connector(&state, id) {
        conn.sign_out().await.map_err(err)?;
    }
    state.connectors.lock().unwrap().remove(&id);
    state.db.delete_account(id).map_err(err)
}

/// One folder may not sit inside another rule's folder: the same file would show up twice
/// and results written by one rule would be picked up by the other.
fn overlaps(a: &Path, b: &Path) -> bool {
    !a.as_os_str().is_empty() && !b.as_os_str().is_empty() && (a.starts_with(b) || b.starts_with(a))
}

#[tauri::command]
fn save_rule(state: State<AppState>, rule: SyncRule) -> Result<SyncRule, String> {
    let rule = SyncRule { name: rule.name.trim().into(), folder_id: rule.folder_id.trim().into(), local_path: rule.local_path.trim().into(), ..rule };
    state.db.account(rule.account_id).map_err(|_| "저장소 계정을 선택해 주세요".to_string())?;
    if rule.folder_id.is_empty() {
        return Err("가져올 원격 폴더를 입력해 주세요".into());
    }
    let local = Path::new(&rule.local_path);
    if !local.is_absolute() {
        return Err("로컬 저장 경로를 선택해 주세요".into());
    }
    let others = state.db.rules().map_err(err)?;
    if let Some(other) = others.iter().find(|o| o.id != rule.id && overlaps(local, Path::new(o.local_path.trim()))) {
        return Err(format!("로컬 저장 경로가 규칙 '{}'의 폴더와 겹칩니다. 서로 다른 폴더를 지정해 주세요.", other.display_name()));
    }
    let id = state.db.save_rule(&rule).map_err(err)?;
    Ok(SyncRule { id, ..rule })
}

/// Remove a rule. Downloaded files stay on disk.
#[tauri::command]
fn delete_rule(state: State<AppState>, id: i64) -> Result<(), String> {
    if state.syncing.load(Ordering::SeqCst) {
        return Err("동기화가 끝난 뒤 다시 시도해 주세요.".into());
    }
    state.db.delete_rule(id).map_err(err)
}

// ---- Syncing -----------------------------------------------------------------------------

/// Forward engine events to the window.
fn forward(app: &AppHandle, event: Event) {
    match event {
        Event::Info(m) => log(app, "info", m),
        Event::Error(m) => log(app, "error", m),
        Event::Progress { current, total, name } => {
            let _ = app.emit("sync-progress", serde_json::json!({ "current": current, "total": total, "name": name }));
        }
        Event::Working(path) => {
            *app.state::<AppState>().working.lock().unwrap() = path.map(Into::into);
            let _ = app.emit("files-changed", ());
        }
    }
}

fn summary_prompt(db: &db::Db) -> String {
    db.get_setting("summary_prompt").ok().flatten().filter(|p| !p.trim().is_empty()).unwrap_or_else(|| DEFAULT_SUMMARY_PROMPT.into())
}

/// Run `work` as the only sync-like activity: downloads and NotebookLM jobs must not overlap.
async fn exclusive<F>(app: &AppHandle, label: &str, work: F) -> Result<Summary, String>
where
    F: std::future::Future<Output = anyhow::Result<Summary>>,
{
    let state = app.state::<AppState>();
    if state.syncing.swap(true, Ordering::SeqCst) {
        return Err("다른 작업이 진행 중입니다. 끝난 뒤 다시 시도해 주세요.".into());
    }
    let _ = app.emit("sync-state", true);
    log(app, "info", format!("{label} 시작"));
    let res = work.await.map_err(err);
    *state.working.lock().unwrap() = None;
    state.syncing.store(false, Ordering::SeqCst);
    let _ = app.emit("sync-state", false);
    match &res {
        Ok(s) => log(
            app,
            if s.failed > 0 { "error" } else { "info" },
            format!("{label} 완료 :: 다운로드 {} · 건너뜀 {} · 전사 {} · 요약 {} · 실패 {}", s.downloaded, s.skipped, s.transcribed, s.summarized, s.failed),
        ),
        Err(e) => log(app, "error", format!("{label} 실패 :: {e}")),
    }
    res
}

/// Bring result files written by older versions up to the current naming.
fn migrate(app: &AppHandle, rule: &SyncRule) {
    let root = Path::new(rule.local_path.trim());
    if root.as_os_str().is_empty() {
        return;
    }
    let moved = files::migrate_sidecars(root, &app.state::<AppState>().db);
    if moved > 0 {
        log(app, "info", format!("전사 · 요약 파일 {moved}개를 새 이름 형식(파일명.m4a.txt)으로 옮겼습니다"));
    }
}

/// Sync one rule.
async fn run_rule(app: &AppHandle, rule: &SyncRule) -> Result<Summary, String> {
    let state = app.state::<AppState>();
    exclusive(app, &format!("동기화 [{}]", rule.display_name()), async {
        migrate(app, rule);
        let conn = connector(&state, rule.account_id)?;
        sync::run(&state.db, conn.as_ref(), rule, &summary_prompt(&state.db), &|e| forward(app, e)).await
    })
    .await
}

/// Sync one rule, or every enabled rule in turn. A rule that fails doesn't stop the others.
async fn run_sync(app: &AppHandle, rule_id: Option<i64>) -> Result<Summary, String> {
    let rules: Vec<SyncRule> = app.state::<AppState>().db.rules().map_err(err)?.into_iter().filter(|r| rule_id.map_or(r.enabled, |id| r.id == id)).collect();
    if rules.is_empty() {
        return Err("실행할 동기화 규칙이 없습니다. 소스에서 규칙을 추가해 주세요.".into());
    }
    let mut total = Summary::default();
    let mut first_error = None;
    for rule in &rules {
        match run_rule(app, rule).await {
            Ok(s) => {
                total.downloaded += s.downloaded;
                total.skipped += s.skipped;
                total.failed += s.failed;
                total.transcribed += s.transcribed;
                total.summarized += s.summarized;
            }
            Err(e) => first_error = first_error.or(Some(e)),
        }
    }
    match first_error {
        Some(e) if rules.len() == 1 => Err(e),
        Some(_) => Err("일부 규칙을 동기화하지 못했습니다. 활동 기록에서 원인을 확인해 주세요.".into()),
        None => Ok(total),
    }
}

#[tauri::command]
async fn sync_now(app: AppHandle, rule_id: Option<i64>) -> Result<Summary, String> {
    run_sync(&app, rule_id).await
}

// ---- Library -----------------------------------------------------------------------------

#[tauri::command]
async fn list_local_files(state: State<'_, AppState>) -> Result<Vec<files::Item>, String> {
    let rules = state.db.rules().map_err(err)?;
    let (db, working) = (state.db.clone(), state.working.lock().unwrap().clone());
    tauri::async_runtime::spawn_blocking(move || files::library(&db, &rules, working.as_deref())).await.map_err(err)
}

/// The rule a library entry belongs to, and its folder.
fn rule_root(state: &AppState, rule_id: i64) -> Result<(SyncRule, PathBuf), String> {
    let rule = state.db.rule(rule_id).map_err(err)?;
    let root = PathBuf::from(rule.local_path.trim());
    Ok((rule, root))
}

/// `kind`: "transcript", "summary", or "self" for a plain text file.
#[tauri::command]
fn read_local_text(state: State<AppState>, rule_id: i64, path: String, kind: String) -> Result<String, String> {
    files::read_text(&rule_root(&state, rule_id)?.1, &path, &kind).map_err(err)
}

#[tauri::command]
fn reveal_local_file(state: State<AppState>, rule_id: i64, path: String) -> Result<(), String> {
    let file = files::resolve(&rule_root(&state, rule_id)?.1, &path).map_err(err)?;
    tauri_plugin_opener::reveal_item_in_dir(file).map_err(err)
}

/// Set the user's own title; empty restores the AI one.
#[tauri::command]
fn set_title(state: State<AppState>, rule_id: i64, path: String, title: String) -> Result<(), String> {
    let file = files::resolve(&rule_root(&state, rule_id)?.1, &path).map_err(err)?;
    let title: String = title.trim().chars().take(120).collect();
    state.db.set_title_user(&file, (!title.is_empty()).then_some(title.as_str())).map_err(err)
}

/// For one recording: redo the transcript (`what` = "transcript"), redo just the summary
/// ("summary"), or create whatever is still missing ("retry").
#[tauri::command]
async fn reprocess_file(app: AppHandle, rule_id: i64, path: String, what: String) -> Result<Summary, String> {
    let state = app.state::<AppState>();
    let (rule, root) = rule_root(&state, rule_id)?;
    let audio = files::resolve(&root, &path).map_err(err)?;
    if !rule.transcribe {
        return Err("이 규칙의 '음성 자동 전사'를 먼저 켜 주세요.".into());
    }
    let label = match what.as_str() {
        "transcript" => "다시 전사",
        "summary" => "요약 다시 만들기",
        _ => "전사 · 요약",
    };
    // Redoing writes over the old result only once the new one exists, so a failure
    // (expired login, network) costs nothing.
    let job = match what.as_str() {
        "retry" => sync::job_for(&audio, &rule, &state.db),
        _ => {
            let wants_title = state.db.recording(&audio).is_ok_and(|r| r.title_user.is_none());
            let (txt, md) = (transcribe::transcript_path(&audio), transcribe::summary_path(&audio));
            let transcript = what == "transcript" || !txt.exists();
            Some(sync::Job { transcript, summary: what == "summary" || rule.summarize || md.exists(), title: wants_title, audio: audio.clone() })
        }
    };
    let sum = exclusive(&app, label, async {
        let mut sum = Summary::default();
        sync::run_jobs(&state.db, &rule, &summary_prompt(&state.db), job.as_slice(), &|e| forward(&app, e), &mut sum).await;
        Ok(sum)
    })
    .await?;
    if sum.failed > 0 {
        let why = state.db.recording(&audio).ok().and_then(|r| r.error).unwrap_or_default();
        return Err(format!("{label}에 실패했습니다. 기존 결과는 그대로 있습니다. {why}"));
    }
    Ok(sum)
}

// ---- Processing --------------------------------------------------------------------------

#[derive(Serialize)]
struct Processing {
    summary_prompt: String,
    default_prompt: &'static str,
}

#[tauri::command]
fn get_processing(state: State<AppState>) -> Processing {
    Processing { summary_prompt: summary_prompt(&state.db), default_prompt: DEFAULT_SUMMARY_PROMPT }
}

/// Empty restores the default instruction.
#[tauri::command]
fn set_summary_prompt(state: State<AppState>, prompt: String) -> Result<Processing, String> {
    state.db.set_setting("summary_prompt", prompt.trim()).map_err(err)?;
    Ok(get_processing(state))
}

/// Is the transcription engine installed and signed in? Takes a few seconds.
#[tauri::command]
async fn check_engine() -> transcribe::EngineStatus {
    transcribe::diagnose().await
}

#[tauri::command]
fn get_activity(state: State<AppState>, limit: Option<u32>) -> Result<Vec<db::Activity>, String> {
    state.db.activity(limit.unwrap_or(300)).map_err(err)
}

// ---- Local API ---------------------------------------------------------------------------

const DEFAULT_API_PORT: u16 = 47615;

#[derive(Serialize, serde::Deserialize, Clone, Copy)]
struct ApiSettings {
    enabled: bool,
    port: u16,
}

#[derive(Serialize)]
struct ApiStatus {
    enabled: bool,
    port: u16,
    running: bool,
    /// Shown only while the API is switched on.
    token: Option<String>,
    error: Option<String>,
}

fn api_settings(db: &db::Db) -> ApiSettings {
    db.get_setting("api")
        .ok()
        .flatten()
        .and_then(|j| serde_json::from_str(&j).ok())
        .unwrap_or(ApiSettings { enabled: false, port: DEFAULT_API_PORT })
}

/// The API token is a credential, so it lives in the OS keychain like the storage ones.
fn api_token(renew: bool) -> anyhow::Result<String> {
    use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
    let entry = keyring::Entry::new("omni-sync", "api-token")?;
    if !renew {
        if let Ok(token) = entry.get_password() {
            return Ok(token);
        }
    }
    let token = URL_SAFE_NO_PAD.encode(rand::random::<[u8; 32]>());
    entry.set_password(&token)?;
    Ok(token)
}

/// Bring the server in line with the saved settings: stop it, then start it if switched on.
async fn apply_api(app: &AppHandle) -> ApiStatus {
    let state = app.state::<AppState>();
    let settings = api_settings(&state.db);
    state.api_stop.lock().unwrap().take(); // dropping the sender stops the old server
    let mut status = ApiStatus { enabled: settings.enabled, port: settings.port, running: false, token: None, error: None };
    if settings.enabled {
        let started: anyhow::Result<String> = async {
            let token = api_token(false)?;
            let listener = tokio::net::TcpListener::bind(("127.0.0.1", settings.port))
                .await
                .map_err(|e| anyhow::anyhow!("포트 {}를 열 수 없습니다 ({e}). 다른 포트를 지정해 주세요.", settings.port))?;
            let ctx = Arc::new(api::Ctx { db: state.db.clone(), token: token.clone(), version: app.package_info().version.to_string() });
            let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
            tauri::async_runtime::spawn(async move {
                let _ = axum::serve(listener, api::router(ctx)).with_graceful_shutdown(async { let _ = stopped.await; }).await;
            });
            *state.api_stop.lock().unwrap() = Some(stop);
            Ok(token)
        }
        .await;
        match started {
            Ok(token) => (status.running, status.token) = (true, Some(token)),
            Err(e) => status.error = Some(format!("{e:#}")),
        }
    }
    *state.api_error.lock().unwrap() = status.error.clone();
    status
}

#[tauri::command]
fn get_api(state: State<AppState>) -> ApiStatus {
    let settings = api_settings(&state.db);
    let running = state.api_stop.lock().unwrap().is_some();
    ApiStatus {
        enabled: settings.enabled,
        port: settings.port,
        running,
        token: running.then(|| api_token(false).ok()).flatten(),
        error: state.api_error.lock().unwrap().clone(),
    }
}

#[tauri::command]
async fn set_api(app: AppHandle, enabled: bool, port: u16) -> Result<ApiStatus, String> {
    if port < 1024 {
        return Err("포트는 1024 이상이어야 합니다".into());
    }
    let json = serde_json::to_string(&ApiSettings { enabled, port }).map_err(err)?;
    app.state::<AppState>().db.set_setting("api", &json).map_err(err)?;
    Ok(apply_api(&app).await)
}

/// Replace the token; every client using the old one stops working.
#[tauri::command]
async fn renew_api_token(app: AppHandle) -> Result<ApiStatus, String> {
    api_token(true).map_err(err)?;
    Ok(apply_api(&app).await)
}

// ---- Updates -----------------------------------------------------------------------------

#[derive(Clone, Serialize)]
struct UpdateInfo {
    version: String,
    current_version: String,
    notes: Option<String>,
    date: Option<String>,
}

/// Ask the release feed whether a newer version exists and remember the answer.
async fn find_update(app: &AppHandle) -> Result<Option<UpdateInfo>, String> {
    use tauri_plugin_updater::UpdaterExt;
    let update = app.updater().map_err(err)?.check().await.map_err(err)?;
    let info = update.as_ref().map(|u| UpdateInfo {
        version: u.version.clone(),
        current_version: u.current_version.clone(),
        notes: u.body.clone().filter(|n| !n.trim().is_empty()),
        date: u.date.and_then(|d| d.format(&time::format_description::well_known::Rfc3339).ok()),
    });
    let state = app.state::<AppState>();
    let label = match &info {
        Some(i) => format!("v{} 업데이트 설치…", i.version),
        None => "업데이트 확인…".into(),
    };
    let _ = state.update_item.set_text(label);
    *state.update.lock().await = update;
    Ok(info)
}

#[tauri::command]
async fn check_update(app: AppHandle) -> Result<Option<UpdateInfo>, String> {
    find_update(&app).await
}

/// Download and install the update found by the last check, reporting progress as
/// `update-progress` events, then restart once no sync is running.
#[tauri::command]
async fn install_update(app: AppHandle) -> Result<(), String> {
    let state = app.state::<AppState>();
    // Keep it in the state until it is installed, so a failed download can be retried.
    let update = state.update.lock().await.clone().ok_or("설치할 업데이트가 없습니다. 다시 확인해 주세요.")?;
    let mut downloaded = 0u64;
    update
        .download_and_install(
            |chunk, total| {
                downloaded += chunk as u64;
                let _ = app.emit("update-progress", serde_json::json!({ "phase": "downloading", "downloaded": downloaded, "total": total }));
            },
            || {
                let _ = app.emit("update-progress", serde_json::json!({ "phase": "installing" }));
            },
        )
        .await
        .map_err(err)?;
    log(&app, "info", format!("업데이트 설치됨 :: {} → {}", update.current_version, update.version));
    // The new version is on disk; never cut a running sync short to switch to it.
    while state.syncing.load(Ordering::SeqCst) {
        let _ = app.emit("update-progress", serde_json::json!({ "phase": "waiting" }));
        tokio::time::sleep(Duration::from_secs(2)).await;
    }
    let _ = app.emit("update-progress", serde_json::json!({ "phase": "restarting" }));
    tokio::time::sleep(Duration::from_millis(800)).await; // let the UI show it
    app.restart()
}

// ---- App shell ---------------------------------------------------------------------------

fn show_window(app: &AppHandle) {
    if let Some(w) = app.get_webview_window("main") {
        let _ = w.show();
        let _ = w.set_focus();
    }
}

/// Where one rule stands with the scheduler.
struct Schedule {
    last: Instant,
    /// The rule as of its last fully successful sync. While it is unchanged, a "no changes"
    /// answer from the connector is enough to skip the run.
    settled: Option<String>,
    /// Consecutive failed runs. Each one doubles the wait, so an expired login or a dead
    /// network isn't hammered every interval.
    failures: u32,
}

/// Seconds to wait before the rule's next scheduled run.
fn wait_secs(interval_minutes: u64, failures: u32) -> u64 {
    let base = interval_minutes * 60;
    base.saturating_mul(1 << failures.min(6)).min(6 * 3600).max(base)
}

/// Once a minute: run every enabled rule whose interval has elapsed and whose source reports changes.
async fn scheduler(handle: AppHandle) {
    let mut schedules: HashMap<i64, Schedule> = HashMap::new();
    for tick in 1u64.. {
        tokio::time::sleep(Duration::from_secs(60)).await;
        // The window checks for updates when it loads; this covers an app left running
        // for days. It only announces: installing is the user's call.
        if !cfg!(debug_assertions) && tick % 360 == 0 {
            if let Ok(Some(info)) = find_update(&handle).await {
                let _ = handle.emit("update-available", info);
            }
        }
        let state = handle.state::<AppState>();
        let Ok(rules) = state.db.rules() else { continue };
        schedules.retain(|id, _| rules.iter().any(|r| r.id == *id));
        for rule in rules.iter().filter(|r| r.enabled && r.interval_minutes > 0) {
            let schedule = schedules.entry(rule.id).or_insert_with(|| Schedule { last: Instant::now(), settled: None, failures: 0 });
            // Busy with a manual sync or a NotebookLM job: look again next minute.
            if state.syncing.load(Ordering::SeqCst) || schedule.last.elapsed() < Duration::from_secs(wait_secs(rule.interval_minutes, schedule.failures)) {
                continue;
            }
            schedule.last = Instant::now();
            let snapshot = serde_json::to_string(rule).ok();
            if schedule.settled.is_some() && schedule.settled == snapshot {
                if let Ok(conn) = connector(&state, rule.account_id) {
                    // On error fall through to a full sync, which reports the problem.
                    if matches!(conn.has_changes(&rule.folder_id).await, Ok(false)) {
                        tracing::debug!("no remote changes, skipping scheduled sync of rule {}", rule.id);
                        continue;
                    }
                }
            }
            match run_rule(&handle, rule).await {
                Ok(s) if s.failed == 0 => {
                    schedule.failures = 0;
                    schedule.settled = snapshot;
                }
                _ => {
                    schedule.failures += 1;
                    schedule.settled = None; // retry in full next time
                    let next = wait_secs(rule.interval_minutes, schedule.failures) / 60;
                    log(&handle, "info", format!("[{}] 실패한 항목이 있어 약 {next}분 뒤 다시 시도합니다", rule.display_name()));
                }
            }
        }
    }
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tracing_subscriber::fmt::init();

    tauri::Builder::default()
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_updater::Builder::new().build())
        .setup(|app| {
            let dir = app.path().app_data_dir()?;
            std::fs::create_dir_all(&dir)?;
            let update_item = MenuItem::with_id(app, "update", "업데이트 확인…", true, None::<&str>)?;
            app.manage(AppState {
                db: Arc::new(db::Db::open(&dir.join("omni-sync.db"))?),
                connectors: Default::default(),
                syncing: AtomicBool::new(false),
                working: Default::default(),
                api_stop: Default::default(),
                api_error: Default::default(),
                update: Default::default(),
                update_item: update_item.clone(),
            });

            let menu = Menu::with_items(
                app,
                &[
                    &MenuItem::with_id(app, "open", "OmniSync 열기", true, None::<&str>)?,
                    &MenuItem::with_id(app, "sync", "지금 동기화", true, None::<&str>)?,
                    &update_item,
                    &MenuItem::with_id(app, "quit", "종료", true, None::<&str>)?,
                ],
            )?;
            // macOS menu bar icons are monochrome templates; elsewhere the app icon is the norm.
            let tray_icon = if cfg!(target_os = "macos") {
                tauri::image::Image::from_bytes(include_bytes!("../icons/tray.png"))?
            } else {
                app.default_window_icon().expect("bundled icon").clone()
            };
            #[allow(deprecated)] // the replacement, `icon_templated`, is not in the Tauri release this builds against
            TrayIconBuilder::new()
                .icon(tray_icon)
                .icon_as_template(cfg!(target_os = "macos"))
                .tooltip("OmniSync")
                .menu(&menu)
                .on_menu_event(|app, event| match event.id.as_ref() {
                    "open" => show_window(app),
                    "sync" => {
                        let app = app.clone();
                        tauri::async_runtime::spawn(async move { run_sync(&app, None).await });
                    }
                    "update" => {
                        // The window owns the update flow (notes, progress, errors).
                        show_window(app);
                        let _ = app.emit("update-requested", ());
                    }
                    "quit" => app.exit(0),
                    _ => {}
                })
                .build(app)?;

            for rule in app.state::<AppState>().db.rules().unwrap_or_default() {
                migrate(app.handle(), &rule);
            }
            let handle = app.handle().clone();
            tauri::async_runtime::spawn(async move {
                if let Some(e) = apply_api(&handle).await.error {
                    log(&handle, "error", format!("API 서버 시작 실패 :: {e}"));
                }
            });
            tauri::async_runtime::spawn(scheduler(app.handle().clone()));
            Ok(())
        })
        // Closing the window keeps the app alive in the tray.
        .on_window_event(|window, event| {
            if let WindowEvent::CloseRequested { api, .. } = event {
                api.prevent_close();
                let _ = window.hide();
            }
        })
        .invoke_handler(tauri::generate_handler![
            get_overview,
            add_account,
            connect_account,
            disconnect_account,
            delete_account,
            save_rule,
            delete_rule,
            sync_now,
            list_local_files,
            read_local_text,
            reveal_local_file,
            set_title,
            reprocess_file,
            get_processing,
            set_summary_prompt,
            check_engine,
            get_activity,
            get_api,
            set_api,
            renew_api_token,
            check_update,
            install_update
        ])
        .build(tauri::generate_context!())
        .expect("error while building tauri application")
        .run(|_app, _event| {
            #[cfg(target_os = "macos")]
            if let tauri::RunEvent::Reopen { .. } = _event {
                show_window(_app); // dock icon click
            }
        });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retry_wait_doubles_up_to_six_hours() {
        assert_eq!(wait_secs(5, 0), 300);
        assert_eq!(wait_secs(5, 1), 600);
        assert_eq!(wait_secs(5, 3), 2400);
        assert_eq!(wait_secs(5, 30), 300 * 64); // doubling stops after six failures
        assert_eq!(wait_secs(60, 30), 6 * 3600); // and never exceeds six hours
        assert_eq!(wait_secs(720, 2), 720 * 60); // never shorter than the interval itself
    }

    #[test]
    fn nested_folders_overlap() {
        assert!(overlaps(Path::new("/a/b"), Path::new("/a")));
        assert!(overlaps(Path::new("/a"), Path::new("/a/b")));
        assert!(overlaps(Path::new("/a"), Path::new("/a")));
        assert!(!overlaps(Path::new("/a/b"), Path::new("/a/bc")));
        assert!(!overlaps(Path::new("/a"), Path::new(""))); // a rule without a folder yet
    }
}
