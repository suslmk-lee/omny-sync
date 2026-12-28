mod api;
mod connectors;
mod core;
mod db;
mod deliver;
mod files;
mod models;

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
    time::{Duration, SystemTime},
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
    /// Why transcription can't run right now (CLI missing, NotebookLM sign-in expired).
    engine_problem: Mutex<Option<String>>,
    /// Deliveries put up for approval since the last notification about them.
    awaiting: std::sync::atomic::AtomicUsize,
    /// Rules a manual sync just got through, for the scheduler to stop backing off on.
    recovered: Mutex<std::collections::HashSet<i64>>,
    /// Follow-up questions NotebookLM is answering right now, by recording.
    asking: Mutex<HashMap<PathBuf, String>>,
    /// Held while sending to a destination, so nothing is ever sent twice at once.
    delivering: tokio::sync::Mutex<()>,
    http: reqwest::Client,
    /// Stops the local API server when sent (or dropped).
    api_stop: Mutex<Option<tokio::sync::oneshot::Sender<()>>>,
    /// Why the API server is not running although it is switched on.
    api_error: Mutex<Option<String>>,
    /// The newer release found by the last check, kept so "install" needs no second lookup.
    update: tokio::sync::Mutex<Option<tauri_plugin_updater::Update>>,
    /// Tray menu entry whose label follows the update state.
    update_item: MenuItem<tauri::Wry>,
}

/// What a sync reports when the server could not be reached at all.
const BUSY: &str = "다른 작업이 진행 중입니다. 끝난 뒤 다시 시도해 주세요.";
const OFFLINE: &str = "인터넷에 연결되어 있지 않거나 저장소 서버가 응답하지 않습니다.";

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

/// Tell the user about something that happened while they weren't looking. Says nothing
/// when notifications are off or the window is already in front of them, and never
/// includes what a recording says.
fn notify(app: &AppHandle, title: &str, body: &str) {
    use tauri_plugin_notification::NotificationExt;
    let off = app.state::<AppState>().db.get_setting("notifications").ok().flatten().as_deref() == Some("0");
    let watching = app.get_webview_window("main").is_some_and(|w| w.is_visible().unwrap_or(false) && w.is_focused().unwrap_or(false));
    if !off && !watching {
        let _ = app.notification().builder().title(title).body(body).show();
    }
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
    /// Why transcription can't run, if the last attempt found out.
    engine_problem: Option<String>,
    providers: Vec<Provider>,
    accounts: Vec<AccountView>,
    /// How each rule's latest run went, by rule id: `{at, ok, text}`.
    last_runs: HashMap<i64, serde_json::Value>,
    rules: Vec<SyncRule>,
}

/// Remember how a rule's latest run (or check) went, for the rule list.
fn record_run(app: &AppHandle, rule_id: i64, ok: bool, text: &str) {
    let at = SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
    let _ = app.state::<AppState>().db.set_setting(&format!("last_run:{rule_id}"), &serde_json::json!({ "at": at, "ok": ok, "text": text }).to_string());
    let _ = app.emit("overview-changed", ());
}

/// Everything the window needs to draw sources and rules.
#[tauri::command(async)] // off the main thread: reads the keychain, which may prompt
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
    Ok(Overview {
        syncing: state.syncing.load(Ordering::SeqCst),
        engine_problem: state.engine_problem.lock().unwrap().clone(),
        providers: connectors::providers(),
        accounts,
        last_runs: rules.iter().filter_map(|r| Some((r.id, serde_json::from_str(&state.db.get_setting(&format!("last_run:{}", r.id)).ok()??).ok()?))).collect(),
        rules,
    })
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

/// Let the window play recordings from a rule's folder. The asset protocol serves nothing
/// outside the folders allowed here.
fn allow_playback(app: &AppHandle, folder: &Path) {
    if folder.is_absolute() {
        let _ = app.asset_protocol_scope().allow_directory(folder, true);
    }
}

/// Folders inside `parent` at the account's storage, for picking where a rule reads from.
#[tauri::command]
async fn list_remote_folders(state: State<'_, AppState>, account_id: i64, parent: Option<String>) -> Result<Vec<connectors::Folder>, String> {
    connector(&state, account_id).map_err(err)?.list_folders(parent.as_deref()).await.map_err(err)
}

#[tauri::command]
fn save_rule(app: AppHandle, state: State<AppState>, rule: SyncRule) -> Result<SyncRule, String> {
    let rule = SyncRule { name: rule.name.trim().into(), folder_id: rule.folder_id.trim().into(), local_path: rule.local_path.trim().into(), ..rule };
    state.db.account(rule.account_id).map_err(|_| "저장소 계정을 선택해 주세요".to_string())?;
    if rule.folder_id.is_empty() {
        return Err("가져올 원격 폴더를 입력해 주세요".into());
    }
    let local = Path::new(&rule.local_path);
    if !local.is_absolute() {
        return Err("로컬 저장 경로를 선택해 주세요".into());
    }
    // Copying a folder into itself would never end.
    let account = state.db.account(rule.account_id).map_err(err)?;
    if account.provider == "local" && overlaps(local, Path::new(&rule.folder_id)) {
        return Err("가져올 폴더와 로컬 저장 경로가 같거나 서로 안에 있습니다. 서로 다른 폴더를 지정해 주세요.".into());
    }
    let others = state.db.rules().map_err(err)?;
    if let Some(other) = others.iter().find(|o| o.id != rule.id && overlaps(local, Path::new(o.local_path.trim()))) {
        return Err(format!("로컬 저장 경로가 규칙 '{}'의 폴더와 겹칩니다. 서로 다른 폴더를 지정해 주세요.", other.display_name()));
    }
    let id = state.db.save_rule(&rule).map_err(err)?;
    allow_playback(&app, local);
    Ok(SyncRule { id, ..rule })
}

/// Remove a rule. Downloaded files stay on disk.
#[tauri::command]
fn delete_rule(state: State<AppState>, id: i64) -> Result<(), String> {
    if state.syncing.load(Ordering::SeqCst) {
        return Err("동기화가 끝난 뒤 다시 시도해 주세요.".into());
    }
    state.db.delete_rule(id).map_err(err)?;
    // Rule ids are reused; the next rule with this one must not inherit its last result.
    state.db.set_setting(&format!("last_run:{id}"), "").map_err(err)
}

// ---- Syncing -----------------------------------------------------------------------------

/// Forward engine events to the window. With `queue_for`, a fresh summary is also lined up
/// for that rule's destinations; a summary the user redid by hand never is.
fn forward(app: &AppHandle, event: Event, queue_for: Option<i64>) {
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
        Event::Summarized(audio) => {
            if let Some(rule_id) = queue_for {
                queue_deliveries(app, rule_id, audio);
            }
        }
        Event::Engine(problem) => {
            let was = std::mem::replace(&mut *app.state::<AppState>().engine_problem.lock().unwrap(), problem.clone());
            if was.is_some() != problem.is_some() {
                let _ = app.emit("overview-changed", ());
            }
            if was.is_none() && problem.is_some() {
                notify(app, "전사를 진행할 수 없습니다", "OmniSync의 '처리' 메뉴에서 전사 엔진 상태를 확인해 주세요.");
            }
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
        return Err(BUSY.into());
    }
    // Released on every way out, so a failure inside can't leave the app "busy" until restart.
    struct Release<'a>(&'a AppHandle);
    impl Drop for Release<'_> {
        fn drop(&mut self) {
            let state = self.0.state::<AppState>();
            *state.working.lock().unwrap() = None;
            state.syncing.store(false, Ordering::SeqCst);
            let _ = self.0.emit("sync-state", false);
        }
    }
    let release = Release(app);
    let _ = app.emit("sync-state", true);
    log(app, "info", format!("{label} 시작"));
    let res = work.await.map_err(|e| if connectors::is_offline(&e) { OFFLINE.to_string() } else { err(e) });
    drop(release);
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
    let res = exclusive(app, &format!("동기화 [{}]", rule.display_name()), async {
        migrate(app, rule);
        let conn = connector(&state, rule.account_id)?;
        sync::run(&state.db, conn.as_ref(), rule, &summary_prompt(&state.db), &|e| forward(app, e, Some(rule.id))).await
    })
    .await;
    flush_deliveries(app).await;
    let name = rule.display_name();
    match &res {
        Ok(s) if s.failed > 0 => record_run(app, rule.id, false, &format!("새 파일 {}개 · 실패 {}건", s.downloaded, s.failed)),
        Ok(s) if s.downloaded > 0 => record_run(app, rule.id, true, &format!("새 파일 {}개", s.downloaded)),
        Ok(_) => record_run(app, rule.id, true, "새 파일 없음"),
        Err(e) if e == BUSY => {} // says nothing about the rule
        Err(e) => record_run(app, rule.id, false, e),
    }
    if res.as_ref().is_ok_and(|s| s.failed == 0) {
        state.recovered.lock().unwrap().insert(rule.id);
    }
    match &res {
        Ok(s) if s.downloaded > 0 || s.summarized > 0 => notify(app, &format!("{name} 동기화 완료"), &format!("새 파일 {}개 · 요약 {}건{}", s.downloaded, s.summarized, if s.failed > 0 { format!(" · 실패 {}건", s.failed) } else { String::new() })),
        Err(e) if e.contains(connectors::gdrive::EXPIRED) => {
            let _ = app.emit("overview-changed", ());
            notify(app, "저장소 로그인이 만료되었습니다", &format!("'{name}' 규칙을 동기화하려면 OmniSync의 '소스'에서 계정을 다시 연결해 주세요."));
        }
        _ => {}
    }
    let awaiting = state.awaiting.swap(0, Ordering::SeqCst);
    if awaiting > 0 {
        notify(app, "전송 승인 대기", &format!("보내기 전 확인이 필요한 요약이 {awaiting}건 있습니다."));
    }
    res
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

/// Recordings whose summary or transcript contains the words.
#[tauri::command]
async fn search_library(state: State<'_, AppState>, query: String) -> Result<Vec<files::Hit>, String> {
    let rules = state.db.rules().map_err(err)?;
    tauri::async_runtime::spawn_blocking(move || files::search(&rules, &query)).await.map_err(err)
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

// Follow-up questions go to NotebookLM outside the one-job-at-a-time lock: each has a
// notebook of its own, so asking doesn't have to wait for a sync or transcription to finish.

/// The recording's conversation, including a question that is still being answered.
fn chat_of(state: &AppState, audio: &Path) -> Result<db::Chat, String> {
    let mut chat = state.db.chat(audio).map_err(err)?;
    chat.asking = state.asking.lock().unwrap().get(audio).cloned();
    Ok(chat)
}

#[tauri::command(async)]
fn get_chat(state: State<AppState>, rule_id: i64, path: String) -> Result<db::Chat, String> {
    let audio = files::resolve(&rule_root(&state, rule_id)?.1, &path).map_err(err)?;
    chat_of(&state, &audio)
}

/// Ask NotebookLM about a recording. The first question uploads the transcript to a
/// notebook of its own, which then stays there until `close_chat`.
#[tauri::command]
async fn ask_chat(app: AppHandle, rule_id: i64, path: String, question: String) -> Result<db::Chat, String> {
    let state = app.state::<AppState>();
    let audio = files::resolve(&rule_root(&state, rule_id)?.1, &path).map_err(err)?;
    let question = question.trim().to_owned();
    if question.is_empty() {
        return Err("질문을 입력해 주세요".into());
    }
    // The question is held here while it is answered, so the window can show it again after
    // looking elsewhere, and a second one can't start (and open a second notebook) meanwhile.
    {
        let mut asking = state.asking.lock().unwrap();
        if asking.contains_key(&audio) {
            return Err("앞의 질문에 답하는 중입니다. 답이 온 뒤에 물어 주세요.".into());
        }
        asking.insert(audio.clone(), question.clone());
    }
    let res = answer(&app, &audio, &question).await;
    state.asking.lock().unwrap().remove(&audio);
    let _ = app.emit("chat-changed", ());
    if let Err(e) = &res {
        // The window may be showing something else by now; the activity log keeps the reason.
        log(&app, "error", format!("질문에 답을 받지 못했습니다 :: {} :: {e}", audio.file_name().unwrap_or_default().to_string_lossy()));
    }
    res?;
    chat_of(&state, &audio)
}

async fn answer(app: &AppHandle, audio: &Path, question: &str) -> Result<(), String> {
    let state = app.state::<AppState>();
    let chat = state.db.chat(audio).map_err(err)?;
    let notebook = match (chat.state, chat.notebook) {
        ("closed", _) => return Err("NotebookLM 세션을 삭제해 더 질문할 수 없습니다".into()),
        (_, Some(notebook)) => notebook,
        _ => {
            let transcript = transcribe::transcript_path(audio);
            if !transcript.is_file() {
                return Err("전사문이 있어야 질문할 수 있습니다".into());
            }
            let name = audio.file_name().unwrap_or_default().to_string_lossy().into_owned();
            let title = state.db.recording(audio).map_err(err)?.title().map_or(name, str::to_owned);
            let notebook = transcribe::chat_open(&title, &transcript).await.map_err(err)?;
            state.db.open_chat(audio, &notebook).map_err(err)?;
            log(app, "info", format!("NotebookLM 질문 세션 시작 :: {title}"));
            notebook
        }
    };
    let answer = transcribe::chat_ask(&notebook, question).await.map_err(err)?;
    state.db.add_chat_message(audio, "user", question).map_err(err)?;
    state.db.add_chat_message(audio, "assistant", &answer).map_err(err)
}

/// Delete the recording's notebook from NotebookLM. What was asked and answered stays
/// readable here, but no further questions are possible.
#[tauri::command]
async fn close_chat(app: AppHandle, rule_id: i64, path: String) -> Result<db::Chat, String> {
    let state = app.state::<AppState>();
    let audio = files::resolve(&rule_root(&state, rule_id)?.1, &path).map_err(err)?;
    if state.asking.lock().unwrap().contains_key(&audio) {
        return Err("질문에 답하는 중입니다. 답이 온 뒤에 삭제해 주세요.".into());
    }
    if let Some(notebook) = state.db.chat(&audio).map_err(err)?.notebook {
        transcribe::chat_close(&notebook).await.map_err(err)?;
        state.db.close_chat(&audio).map_err(err)?;
        log(&app, "info", format!("NotebookLM 질문 세션 삭제 :: {}", audio.file_name().unwrap_or_default().to_string_lossy()));
    }
    chat_of(&state, &audio)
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
        sync::run_jobs(&state.db, &rule, &summary_prompt(&state.db), job.as_slice(), &|e| forward(&app, e, None), &mut sum).await;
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
async fn check_engine(app: AppHandle) -> transcribe::EngineStatus {
    let status = transcribe::diagnose().await;
    if status.installed && status.signed_in {
        // The user fixed it (signed in again): stop warning before the next sync proves it.
        if app.state::<AppState>().engine_problem.lock().unwrap().take().is_some() {
            let _ = app.emit("overview-changed", ());
        }
    }
    status
}

#[tauri::command]
fn get_activity(state: State<AppState>, limit: Option<u32>) -> Result<Vec<db::Activity>, String> {
    state.db.activity(limit.unwrap_or(300)).map_err(err)
}

// ---- Sending to destinations -------------------------------------------------------------

const MAX_ATTEMPTS: i64 = 5;

fn now() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64)
}

/// A failed delivery is retried after 1, 2, 4 and 8 minutes.
fn retry_due(attempts: i64, updated_at: i64, now: i64) -> bool {
    now - updated_at >= 60 * (1 << (attempts - 1).clamp(0, 10))
}

fn destination_secret(id: i64) -> anyhow::Result<keyring::Entry> {
    Ok(keyring::Entry::new("omni-sync", &format!("destination:{id}"))?)
}

/// The destination's webhook address, password or token from the keychain.
fn read_secret(dest: &db::Destination, config: &deliver::Config) -> anyhow::Result<String> {
    match destination_secret(dest.id)?.get_password() {
        Ok(secret) => Ok(secret),
        // A mail server that takes mail without signing in has no password to keep.
        Err(keyring::Error::NoEntry) if dest.kind == "email" && config.username.trim().is_empty() => Ok(String::new()),
        Err(_) => anyhow::bail!("저장된 접속 정보를 읽을 수 없습니다. 전송 대상을 다시 저장해 주세요."),
    }
}

/// What would be sent about a recording right now.
fn message_for(state: &AppState, audio: &Path, include_transcript: bool) -> anyhow::Result<deliver::Message> {
    let read = |path: PathBuf| std::fs::read_to_string(path).ok().filter(|t| !t.trim().is_empty());
    let summary = read(transcribe::summary_path(audio)).ok_or_else(|| anyhow::anyhow!("이 녹음에는 아직 요약이 없습니다"))?;
    let filename = audio.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let rules = state.db.rules()?;
    let rule = rules.iter().find(|r| !r.local_path.trim().is_empty() && audio.starts_with(r.local_path.trim()));
    let item = state.db.item_for(audio)?;
    Ok(deliver::Message {
        title: state.db.recording(audio)?.title().map_or_else(|| filename.clone(), str::to_owned),
        rule_name: rule.map(SyncRule::display_name).unwrap_or_default(),
        filename,
        summary,
        transcript: include_transcript.then(|| read(transcribe::transcript_path(audio))).flatten(),
        item_id: item.as_ref().map(|i| i.id),
        recorded_at: item.map(|i| i.modified_time).filter(|t| !t.is_empty()),
    })
}

/// A summary was just made under `rule_id`: line it up for every destination that takes that
/// rule. Destinations in approval mode keep it waiting; the others send on the next flush.
fn queue_deliveries(app: &AppHandle, rule_id: i64, audio: &Path) {
    let state = app.state::<AppState>();
    for dest in state.db.destinations().unwrap_or_default() {
        let config = deliver::Config::parse(&dest.config);
        // Only a newly queued delivery waits for approval; one already sent or declined stays as it is.
        if dest.enabled && config.covers(rule_id) && state.db.queue_delivery(dest.id, audio).is_ok_and(|(_, new)| new) && !config.auto {
            state.awaiting.fetch_add(1, Ordering::SeqCst);
            log(app, "info", format!("전송 승인 대기 :: {} → {}", audio.file_name().unwrap_or_default().to_string_lossy(), dest.name));
        }
    }
    let _ = app.emit("deliveries-changed", ());
}

/// Mate files recordings by what was said, so it always gets the transcript; the others
/// only when the user asked for it.
fn wants_transcript(kind: &str, config: &deliver::Config) -> bool {
    kind == "mate" || config.include_transcript
}

/// Send one delivery and record the outcome.
/// `by_user` is false for the automatic flush, which works from a list read earlier: by
/// the time its turn comes the user may have sent or declined the delivery already.
async fn send_one(app: &AppHandle, id: i64, by_user: bool) -> Result<(), String> {
    let state = app.state::<AppState>();
    let _one_at_a_time = state.delivering.lock().await;
    let delivery = state.db.delivery(id).map_err(err)?;
    if !by_user && !matches!(delivery.status.as_str(), "pending" | "failed") {
        return Ok(());
    }
    if delivery.status == "sending" {
        return Err("이미 보내는 중입니다".into());
    }
    let dest = state.db.destination(delivery.destination_id).map_err(err)?;
    if !dest.enabled {
        return Err(format!("전송 대상 '{}'이(가) 꺼져 있습니다", dest.name));
    }
    let config = deliver::Config::parse(&dest.config);
    let audio = PathBuf::from(&delivery.local_path);
    let name = audio.file_name().unwrap_or_default().to_string_lossy().into_owned();

    let prepared = message_for(&state, &audio, wants_transcript(&dest.kind, &config))
        .and_then(|msg| Ok((msg, read_secret(&dest, &config)?)));
    let result = match prepared {
        Err(e) => Err(deliver::SendError { permanent: true, message: format!("{e:#}") }),
        Ok((msg, secret)) => {
            // Marked before the network call: if the app dies in between, the delivery shows
            // up as "unknown" instead of being sent a second time.
            state.db.set_delivery(id, "sending", None, false).map_err(err)?;
            deliver::send(&state.http, &dest.kind, &config, &secret, &msg).await
        }
    };
    let outcome = match result {
        Ok(note) => {
            state.db.set_delivery(id, "sent", None, true).map_err(err)?;
            let _ = state.db.set_delivery_note(id, note.as_deref());
            log(app, "info", format!("전송 완료 :: {name} → {}{}", dest.name, note.map(|n| format!(" :: {n}")).unwrap_or_default()));
            Ok(())
        }
        Err(e) => {
            let status = if e.permanent || delivery.attempts + 1 >= MAX_ATTEMPTS { "stopped" } else { "failed" };
            state.db.set_delivery(id, status, Some(&e.message), true).map_err(err)?;
            let next = if status == "failed" { "잠시 뒤 다시 시도합니다" } else { "내보내기에서 확인해 주세요" };
            log(app, "error", format!("전송 실패 :: {name} → {} :: {} ({next})", dest.name, e.message));
            if status == "stopped" {
                notify(app, "전송하지 못했습니다", &format!("'{}'(으)로 보내지 못한 요약이 있습니다. OmniSync의 '내보내기'에서 확인해 주세요.", dest.name));
            }
            Err(e.message)
        }
    };
    let _ = app.emit("deliveries-changed", ());
    outcome
}

/// Send what is ready to go without asking: new items for automatic destinations, and
/// failed ones whose retry time has come.
async fn flush_deliveries(app: &AppHandle) {
    let state = app.state::<AppState>();
    let destinations: HashMap<i64, db::Destination> = state.db.destinations().unwrap_or_default().into_iter().map(|d| (d.id, d)).collect();
    for d in state.db.deliveries(1000).unwrap_or_default() {
        let Some(dest) = destinations.get(&d.destination_id).filter(|dest| dest.enabled) else { continue };
        let ready = match d.status.as_str() {
            "pending" => deliver::Config::parse(&dest.config).auto,
            "failed" => retry_due(d.attempts, d.updated_at, now()),
            _ => false,
        };
        if ready {
            let _ = send_one(app, d.id, false).await;
        }
    }
}

#[derive(Serialize)]
struct DestinationView {
    id: i64,
    kind: String,
    name: String,
    enabled: bool,
    config: deliver::Config,
    has_secret: bool,
}

#[derive(serde::Deserialize)]
struct DestinationInput {
    id: i64,
    kind: String,
    name: String,
    enabled: bool,
    config: deliver::Config,
}

#[tauri::command(async)]
fn list_destinations(state: State<AppState>) -> Result<Vec<DestinationView>, String> {
    Ok(state
        .db
        .destinations()
        .map_err(err)?
        .into_iter()
        .map(|d| DestinationView {
            config: deliver::Config::parse(&d.config),
            // Asked without reading the secret itself, so listing never opens a keychain prompt.
            has_secret: state.db.get_setting(&format!("destination:{}:secret", d.id)).ok().flatten().is_some(),
            id: d.id,
            kind: d.kind,
            name: d.name,
            enabled: d.enabled,
        })
        .collect())
}

/// Create or change a destination. `secret` (webhook URL or SMTP password) is only needed
/// when it is new or being replaced.
#[tauri::command]
fn save_destination(state: State<AppState>, destination: DestinationInput, secret: Option<String>) -> Result<i64, String> {
    let secret = secret.map(|s| s.trim().to_owned()).filter(|s| !s.is_empty());
    let mut config = destination.config;
    config.to = config.to.iter().map(|t| t.trim().to_owned()).filter(|t| !t.is_empty()).collect();
    let name = destination.name.trim();
    if name.is_empty() {
        return Err("이름을 입력해 주세요".into());
    }
    let existing = if destination.id == 0 { None } else { Some(state.db.destination(destination.id).map_err(err)?) };
    if existing.is_none() && secret.is_none() && (destination.kind != "email" || !config.username.trim().is_empty()) {
        return Err(match destination.kind.as_str() {
            "slack" => "Webhook 주소를 입력해 주세요",
            "mate" => "Mate 개인 API 토큰을 입력해 주세요",
            _ => "SMTP 비밀번호를 입력해 주세요",
        }
        .into());
    }
    deliver::validate(&destination.kind, &config, secret.as_deref())?;

    // A passed test only counts for the settings it was run with.
    let before = existing.as_ref().map(|d| deliver::Config::parse(&d.config));
    let same_route = before.as_ref().is_some_and(|b| secret.is_none() && (&b.url, &b.host, b.port, &b.username, &b.from, &b.to) == (&config.url, &config.host, config.port, &config.username, &config.from, &config.to));
    config.tested = same_route && before.as_ref().is_some_and(|b| b.tested);
    if config.auto && !config.tested {
        return Err("자동 전송은 시험 전송이 성공한 뒤에 켤 수 있습니다. 먼저 '확인 후 전송'으로 저장하고 시험 전송을 해 주세요.".into());
    }
    // Switching to automatic is about what comes next: what was waiting for approval until
    // now doesn't all go out at once.
    if config.auto && before.as_ref().is_some_and(|b| !b.auto) {
        state.db.skip_pending(destination.id).map_err(err)?;
    }
    let kind = existing.map_or(destination.kind, |d| d.kind);
    let id = state
        .db
        .save_destination(&db::Destination { id: destination.id, kind, name: name.into(), enabled: destination.enabled, config: serde_json::to_string(&config).map_err(err)? })
        .map_err(err)?;
    if let Some(secret) = secret {
        destination_secret(id).and_then(|e| Ok(e.set_password(&secret)?)).map_err(err)?;
        state.db.set_setting(&format!("destination:{id}:secret"), "1").map_err(err)?;
    }
    Ok(id)
}

#[tauri::command]
fn delete_destination(state: State<AppState>, id: i64) -> Result<(), String> {
    if let Ok(entry) = destination_secret(id) {
        let _ = entry.delete_credential();
    }
    state.db.delete_destination(id).map_err(err)
}

/// Send a harmless sample, so the user can see where messages land before real ones go out.
#[tauri::command]
async fn test_destination(app: AppHandle, id: i64) -> Result<(), String> {
    let state = app.state::<AppState>();
    let dest = state.db.destination(id).map_err(err)?;
    let mut config = deliver::Config::parse(&dest.config);
    let secret = read_secret(&dest, &config).map_err(err)?;
    let sample = deliver::Message {
        title: "OmniSync 시험 전송".into(),
        rule_name: dest.name.clone(),
        filename: "실제 녹음이 아닙니다".into(),
        summary: "**한 줄 요약**
이 메시지가 보이면 전송 설정이 올바른 것입니다.

**핵심 내용**
* 실제 녹음의 요약은 이런 형식으로 전송됩니다.".into(),
        transcript: None,
        item_id: None,
        recorded_at: None,
    };
    let _one_at_a_time = state.delivering.lock().await;
    match deliver::test(&state.http, &dest.kind, &config, &secret, &sample).await {
        Ok(()) => {
            config.tested = true;
            state.db.save_destination(&db::Destination { config: serde_json::to_string(&config).map_err(err)?, ..dest.clone() }).map_err(err)?;
            log(&app, "info", format!("시험 전송 완료 :: {}", dest.name));
            Ok(())
        }
        Err(e) => {
            log(&app, "error", format!("시험 전송 실패 :: {} :: {}", dest.name, e.message));
            Err(e.message)
        }
    }
}

#[derive(Serialize)]
struct DeliveryView {
    #[serde(flatten)]
    delivery: db::Delivery,
    destination: String,
    kind: String,
    title: String,
    filename: String,
}

#[tauri::command]
fn list_deliveries(state: State<AppState>) -> Result<Vec<DeliveryView>, String> {
    let destinations: HashMap<i64, db::Destination> = state.db.destinations().map_err(err)?.into_iter().map(|d| (d.id, d)).collect();
    Ok(state
        .db
        .deliveries(200)
        .map_err(err)?
        .into_iter()
        .filter_map(|delivery| {
            let dest = destinations.get(&delivery.destination_id)?;
            let path = Path::new(&delivery.local_path);
            let filename = path.file_name()?.to_string_lossy().into_owned();
            let title = state.db.recording(path).ok().and_then(|r| r.title().map(str::to_owned)).unwrap_or_else(|| filename.clone());
            Some(DeliveryView { destination: dest.name.clone(), kind: dest.kind.clone(), title, filename, delivery })
        })
        .collect())
}

/// Exactly what a waiting delivery would send.
#[tauri::command]
fn preview_delivery(state: State<AppState>, id: i64) -> Result<String, String> {
    let delivery = state.db.delivery(id).map_err(err)?;
    let dest = state.db.destination(delivery.destination_id).map_err(err)?;
    let msg = message_for(&state, Path::new(&delivery.local_path), wants_transcript(&dest.kind, &deliver::Config::parse(&dest.config))).map_err(err)?;
    Ok(deliver::preview(&dest.kind, &msg))
}

/// Approve a waiting delivery, or send one again.
#[tauri::command]
async fn send_delivery(app: AppHandle, id: i64) -> Result<(), String> {
    send_one(&app, id, true).await
}

/// Decline a waiting delivery; it won't be offered or sent again.
#[tauri::command]
fn skip_delivery(app: AppHandle, state: State<AppState>, id: i64) -> Result<(), String> {
    state.db.set_delivery(id, "skipped", None, false).map_err(err)?;
    let _ = app.emit("deliveries-changed", ());
    Ok(())
}

/// Send a recording from the library to a destination right now.
#[tauri::command]
async fn send_now(app: AppHandle, destination_id: i64, rule_id: i64, path: String) -> Result<(), String> {
    let id = {
        let state = app.state::<AppState>();
        let audio = files::resolve(&rule_root(&state, rule_id)?.1, &path).map_err(err)?;
        state.db.queue_delivery(destination_id, &audio).map_err(err)?.0
    };
    send_one(&app, id, true).await
}

// ---- Preferences -------------------------------------------------------------------------

#[derive(Serialize)]
struct Preferences {
    /// Start with the Mac, hidden in the menu bar.
    autostart: bool,
    notifications: bool,
}

#[tauri::command]
fn get_preferences(app: AppHandle, state: State<AppState>) -> Preferences {
    use tauri_plugin_autostart::ManagerExt;
    Preferences {
        autostart: app.autolaunch().is_enabled().unwrap_or(false),
        notifications: state.db.get_setting("notifications").ok().flatten().as_deref() != Some("0"),
    }
}

#[tauri::command]
fn set_autostart(app: AppHandle, state: State<AppState>, enabled: bool) -> Result<Preferences, String> {
    use tauri_plugin_autostart::ManagerExt;
    let launcher = app.autolaunch();
    if enabled { launcher.enable() } else { launcher.disable() }.map_err(err)?;
    Ok(get_preferences(app, state))
}

#[tauri::command]
fn set_notifications(app: AppHandle, state: State<AppState>, enabled: bool) -> Result<Preferences, String> {
    state.db.set_setting("notifications", if enabled { "1" } else { "0" }).map_err(err)?;
    if enabled {
        use tauri_plugin_notification::NotificationExt;
        // Shown right away so macOS asks for permission now, not in the middle of the night.
        let _ = app.notification().builder().title("알림이 켜졌습니다").body("동기화 결과와 확인이 필요한 일을 알려 드립니다.").show();
    }
    Ok(get_preferences(app, state))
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
        match entry.get_password() {
            Ok(token) => return Ok(token),
            Err(keyring::Error::NoEntry) => {}
            // A locked keychain or a declined prompt: making a new token here would quietly
            // lock out every program that uses the current one.
            Err(e) => anyhow::bail!("키체인에서 API 토큰을 읽지 못했습니다: {e}"),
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

#[tauri::command(async)]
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
    /// When the rule runs next. Wall-clock time, so hours spent asleep count: a Mac that
    /// wakes up syncs right away instead of waiting out the rest of the interval.
    due: SystemTime,
    /// The rule as of its last fully successful sync. While it is unchanged, a "no changes"
    /// answer from the connector is enough to skip the run.
    settled: Option<String>,
    /// When the rule last ran in full, as opposed to being skipped for lack of changes.
    full_at: SystemTime,
    /// Consecutive failed runs. Each one doubles the wait, so an expired login or a dead
    /// network isn't hammered every interval.
    failures: u32,
}

/// Seconds to wait before retrying a rule whose last `failures` runs failed. Each failure
/// doubles the wait (up to 6 hours). Being offline usually passes quickly (a Mac that just
/// woke up, Wi-Fi reconnecting), so that starts over at 2 minutes instead of a whole interval.
fn retry_secs(interval_minutes: u64, failures: u32, offline: bool) -> u64 {
    let base = interval_minutes * 60;
    let doubled = |from: u64| from.saturating_mul(1 << failures.saturating_sub(1).min(6));
    let normal = doubled(base * 2).min(6 * 3600).max(base);
    if offline { doubled(120).min(normal) } else { normal }
}

/// Once a minute: run every enabled rule whose interval has elapsed and whose source reports changes.
async fn scheduler(handle: AppHandle) {
    let mut schedules: HashMap<i64, Schedule> = HashMap::new();
    for tick in 1u64.. {
        tokio::time::sleep(Duration::from_secs(60)).await;
        // The window checks for updates when it loads; this covers an app left running
        // for days. It only announces: installing is the user's call.
        if !cfg!(debug_assertions) && tick % 360 == 0 {
            if let Ok(Ok(Some(info))) = tokio::time::timeout(Duration::from_secs(60), find_update(&handle)).await {
                let _ = handle.emit("update-available", info);
            }
        }
        flush_deliveries(&handle).await; // retries that have come due
        let state = handle.state::<AppState>();
        let Ok(rules) = state.db.rules() else { continue };
        schedules.retain(|id, _| rules.iter().any(|r| r.id == *id));
        for rule in rules.iter().filter(|r| r.enabled && r.interval_minutes > 0) {
            // A rule's first run comes on the first tick: a minute after launch, or after it is added.
            let schedule = schedules.entry(rule.id).or_insert_with(|| Schedule { due: SystemTime::now(), settled: None, failures: 0, full_at: SystemTime::UNIX_EPOCH });
            let interval = Duration::from_secs(rule.interval_minutes * 60);
            // A sync the user started went through: whatever made this rule back off is over.
            if state.recovered.lock().unwrap().remove(&rule.id) && schedule.failures > 0 {
                schedule.failures = 0;
                schedule.due = schedule.due.min(SystemTime::now() + interval);
            }
            // The clock was set back a long way: don't wait for a time that is now far off.
            if schedule.due.duration_since(SystemTime::now()).is_ok_and(|d| d > Duration::from_secs(7 * 3600) + interval) {
                schedule.due = SystemTime::now();
            }
            // Busy with a manual sync or a NotebookLM job: look again next minute.
            if state.syncing.load(Ordering::SeqCst) || SystemTime::now() < schedule.due {
                continue;
            }
            // An earlier rule in this round may have run for an hour: use the rule as it is now.
            let Some(rule) = state.db.rule(rule.id).ok().filter(|r| r.enabled && r.interval_minutes > 0) else { continue };
            let rule = &rule;
            schedule.due = SystemTime::now() + interval;
            let snapshot = serde_json::to_string(rule).ok();
            // Every six hours a full run happens regardless: it brings back files deleted
            // locally, which the source's change feed knows nothing about.
            let recent = schedule.full_at.elapsed().is_ok_and(|d| d < Duration::from_secs(6 * 3600));
            // Two rules on one folder share its change feed, and the first to ask uses it up.
            let shared = rules.iter().any(|r| r.id != rule.id && r.account_id == rule.account_id && r.folder_id.trim() == rule.folder_id.trim());
            if recent && !shared && schedule.settled.is_some() && schedule.settled == snapshot {
                if let Ok(conn) = connector(&state, rule.account_id) {
                    // On error fall through to a full sync, which reports the problem.
                    if matches!(conn.has_changes(&rule.folder_id).await, Ok(false)) {
                        tracing::debug!("no remote changes, skipping scheduled sync of rule {}", rule.id);
                        record_run(&handle, rule.id, true, "새 파일 없음");
                        continue;
                    }
                }
            }
            match run_rule(&handle, rule).await {
                // Items that failed (a file too big to export, a recording NotebookLM rejects)
                // are retried on the next regular run; they don't slow the rule down for the rest.
                // The rule is settled only when nothing is left to retry: a recording waiting
                // out its delay needs the next run even if the source reports no changes.
                Ok(s) if s.failed == 0 => {
                    schedule.failures = 0;
                    schedule.full_at = SystemTime::now();
                    schedule.settled = snapshot.filter(|_| s.deferred == 0);
                }
                // Some items failed (a file too big to export, NotebookLM unreachable). The
                // rule keeps running, at most an hour apart, so new files still arrive soon
                // without the same failure being logged every few minutes.
                Ok(_) => {
                    schedule.failures += 1;
                    schedule.full_at = SystemTime::now();
                    schedule.settled = None;
                    schedule.due = SystemTime::now() + Duration::from_secs(retry_secs(rule.interval_minutes, schedule.failures, false).min(3600).max(interval.as_secs()));
                }
                // Something else got in first; not a failure. The change feed may have been
                // read already, so the next run must be a full one.
                Err(e) if e == BUSY => {
                    schedule.settled = None;
                    schedule.due = SystemTime::now() + Duration::from_secs(60);
                }
                Err(e) => {
                    schedule.failures += 1;
                    schedule.settled = None;
                    let offline = e == OFFLINE;
                    let wait = retry_secs(rule.interval_minutes, schedule.failures, offline);
                    schedule.due = SystemTime::now() + Duration::from_secs(wait);
                    let why = if offline { "연결이 돌아오는지" } else { "동기화하지 못해" };
                    log(&handle, "info", format!("[{}] {why} 약 {}분 뒤 다시 확인합니다", rule.display_name(), wait.div_ceil(60)));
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
        .plugin(tauri_plugin_notification::init())
        // Started at login, the app goes straight to the menu bar without opening its window.
        .plugin(tauri_plugin_autostart::init(tauri_plugin_autostart::MacosLauncher::LaunchAgent, Some(vec!["--hidden"])))
        .setup(|app| {
            let dir = app.path().app_data_dir()?;
            std::fs::create_dir_all(&dir)?;
            let db = match db::Db::open(&dir.join("omni-sync.db")) {
                Ok(db) => db,
                // Without its data the app can't do anything; say why instead of just not appearing.
                Err(e) => {
                    use tauri_plugin_dialog::{DialogExt, MessageDialogKind};
                    tracing::error!("데이터를 열 수 없음: {e:#}");
                    let handle = app.handle().clone();
                    app.dialog()
                        .message(format!("저장된 데이터를 열 수 없어 OmniSync를 시작하지 못했습니다.\n\n{e:#}\n\n데이터 위치: {}", dir.display()))
                        .title("OmniSync")
                        .kind(MessageDialogKind::Error)
                        .show(move |_| handle.exit(1));
                    return Ok(());
                }
            };
            let update_item = MenuItem::with_id(app, "update", "업데이트 확인…", true, None::<&str>)?;
            app.manage(AppState {
                db: Arc::new(db),
                connectors: Default::default(),
                syncing: AtomicBool::new(false),
                working: Default::default(),
                engine_problem: Default::default(),
                awaiting: Default::default(),
                recovered: Default::default(),
                asking: Default::default(),
                delivering: Default::default(),
                // No overall read limit here: each send sets its own (Mate may take 90 seconds to answer).
                http: reqwest::Client::builder().connect_timeout(Duration::from_secs(15)).build().unwrap_or_default(),
                api_stop: Default::default(),
                api_error: Default::default(),
                update: Default::default(),
                update_item: update_item.clone(),
            });
            // The window is made here, not from the config: its first calls need the state above.
            // Started at login (--hidden), the app stays in the menu bar until asked for.
            let hidden = std::env::args().any(|a| a == "--hidden");
            tauri::WebviewWindowBuilder::from_config(app.handle(), &app.config().app.windows[0])?.visible(!hidden).build()?;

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
                allow_playback(app.handle(), Path::new(rule.local_path.trim()));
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
            list_remote_folders,
            search_library,
            read_local_text,
            reveal_local_file,
            set_title,
            reprocess_file,
            get_chat,
            ask_chat,
            close_chat,
            get_processing,
            set_summary_prompt,
            check_engine,
            get_activity,
            get_preferences,
            set_autostart,
            set_notifications,
            list_destinations,
            save_destination,
            delete_destination,
            test_destination,
            list_deliveries,
            preview_delivery,
            send_delivery,
            skip_delivery,
            send_now,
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
        assert_eq!(retry_secs(5, 1, false), 600);
        assert_eq!(retry_secs(5, 3, false), 2400);
        assert_eq!(retry_secs(5, 30, false), 6 * 3600); // never more than six hours
        assert_eq!(retry_secs(720, 2, false), 720 * 60); // never shorter than the interval itself
        assert_eq!(retry_secs(20, 1, true), 120); // offline: back in two minutes
        assert_eq!(retry_secs(20, 3, true), 480);
        assert_eq!(retry_secs(20, 9, true), 7680); // tops out at about two hours
    }

    #[test]
    fn nested_folders_overlap() {
        assert!(overlaps(Path::new("/a/b"), Path::new("/a")));
        assert!(overlaps(Path::new("/a"), Path::new("/a/b")));
        assert!(overlaps(Path::new("/a"), Path::new("/a")));
        assert!(!overlaps(Path::new("/a/b"), Path::new("/a/bc")));
        assert!(!overlaps(Path::new("/a"), Path::new(""))); // a rule without a folder yet
    }

    #[test]
    fn failed_deliveries_wait_longer_each_time() {
        assert!(!retry_due(1, 1000, 1059) && retry_due(1, 1000, 1060));
        assert!(!retry_due(3, 1000, 1239) && retry_due(3, 1000, 1240));
        assert!(retry_due(0, 1000, 1060)); // never attempted counts like the first retry
    }
}
