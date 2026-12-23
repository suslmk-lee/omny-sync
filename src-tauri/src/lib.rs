mod connectors;
mod core;
mod db;
mod files;
mod models;

use std::{
    collections::HashMap,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    time::{Duration, Instant},
};

use connectors::{gdrive::Credentials, StorageConnector};
use serde::Serialize;
use tauri::{
    menu::{Menu, MenuItem},
    tray::TrayIconBuilder,
    AppHandle, Emitter, Manager, State, WindowEvent,
};

use crate::core::sync::{self, Event, Summary};
use models::SyncRule;

struct AppState {
    db: db::Db,
    connectors: HashMap<&'static str, Arc<dyn StorageConnector>>,
    syncing: AtomicBool,
    /// The newer release found by the last check, kept so "install" needs no second lookup.
    update: tokio::sync::Mutex<Option<tauri_plugin_updater::Update>>,
    /// Tray menu entry whose label follows the update state.
    update_item: MenuItem<tauri::Wry>,
}

#[derive(Clone, Serialize)]
struct UpdateInfo {
    version: String,
    current_version: String,
    notes: Option<String>,
    date: Option<String>,
}

#[derive(Serialize)]
struct AppStatus {
    connected: bool,
    email: Option<String>,
    has_client: bool,
    syncing: bool,
    rule: SyncRule,
}

fn err(e: impl std::fmt::Display) -> String {
    format!("{e:#}")
}

fn log(app: &AppHandle, level: &str, message: String) {
    match level {
        "error" => tracing::error!("{message}"),
        _ => tracing::info!("{message}"),
    }
    let _ = app.emit("log", serde_json::json!({ "level": level, "message": message }));
}

#[tauri::command]
fn get_status(state: State<AppState>) -> Result<AppStatus, String> {
    let creds = Credentials::load();
    Ok(AppStatus {
        connected: creds.as_ref().is_some_and(|c| c.refresh_token.is_some()),
        email: creds.as_ref().and_then(|c| c.email.clone()),
        has_client: creds.is_some(),
        syncing: state.syncing.load(Ordering::SeqCst),
        rule: state.db.get_rule().map_err(err)?,
    })
}

#[tauri::command]
fn save_rule(state: State<AppState>, rule: SyncRule) -> Result<(), String> {
    if !state.connectors.contains_key(rule.source_type.as_str()) {
        return Err(format!("지원하지 않는 소스: {}", rule.source_type));
    }
    state.db.save_rule(&SyncRule { id: 1, ..rule }).map_err(err)
}

/// Empty id/secret = reuse the client already stored in the keychain.
#[tauri::command]
async fn gdrive_connect(app: AppHandle, state: State<'_, AppState>, client_id: String, client_secret: String) -> Result<(), String> {
    let (id, secret) = (client_id.trim(), client_secret.trim());
    if !id.is_empty() && !secret.is_empty() {
        Credentials { client_id: id.into(), client_secret: secret.into(), ..Default::default() }.save().map_err(err)?;
    }
    let res = state.connectors["gdrive"].authenticate().await.map_err(err);
    match &res {
        Ok(()) => log(&app, "info", "Google Drive 계정 연결됨".into()),
        Err(e) => log(&app, "error", format!("Google Drive 연결 실패 :: {e}")),
    }
    res
}

#[tauri::command]
async fn gdrive_disconnect(state: State<'_, AppState>) -> Result<(), String> {
    state.connectors["gdrive"].sign_out().await.map_err(err)
}

#[tauri::command]
async fn sync_now(app: AppHandle) -> Result<Summary, String> {
    run_sync(&app).await
}

async fn run_sync(app: &AppHandle) -> Result<Summary, String> {
    let state = app.state::<AppState>();
    if state.syncing.swap(true, Ordering::SeqCst) {
        return Err("이미 동기화가 진행 중입니다".into());
    }
    let _ = app.emit("sync-state", true);
    log(app, "info", "동기화 시작".into());

    let res = async {
        let rule = state.db.get_rule()?;
        let conn = state.connectors.get(rule.source_type.as_str()).ok_or_else(|| anyhow::anyhow!("지원하지 않는 소스: {}", rule.source_type))?;
        let emit = |e: Event| match e {
            Event::Info(m) => log(app, "info", m),
            Event::Error(m) => log(app, "error", m),
            Event::Progress { current, total, name } => {
                let _ = app.emit("sync-progress", serde_json::json!({ "current": current, "total": total, "name": name }));
            }
        };
        sync::run(&state.db, &rule.source_type, conn.as_ref(), &rule, &emit).await
    }
    .await
    .map_err(err);

    state.syncing.store(false, Ordering::SeqCst);
    let _ = app.emit("sync-state", false);
    match &res {
        Ok(s) => log(app, if s.failed > 0 { "error" } else { "info" }, format!("동기화 완료 :: 다운로드 {} · 건너뜀 {} · 전사 {} · 요약 {} · 실패 {}", s.downloaded, s.skipped, s.transcribed, s.summarized, s.failed)),
        Err(e) => log(app, "error", format!("동기화 실패 :: {e}")),
    }
    res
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

fn synced_root(state: &AppState) -> Result<std::path::PathBuf, String> {
    let rule = state.db.get_rule().map_err(err)?;
    match rule.local_path.trim() {
        "" => Err("로컬 저장 경로가 설정되지 않았습니다".into()),
        p => Ok(p.into()),
    }
}

#[tauri::command]
async fn list_local_files(state: State<'_, AppState>) -> Result<Vec<files::LocalFile>, String> {
    let root = synced_root(&state)?;
    tauri::async_runtime::spawn_blocking(move || files::list(&root)).await.map_err(err)
}

/// `kind`: "transcript", "summary", or "self" for a plain text file.
#[tauri::command]
fn read_local_text(state: State<AppState>, path: String, kind: String) -> Result<String, String> {
    files::read_text(&synced_root(&state)?, &path, &kind).map_err(err)
}

#[tauri::command]
fn reveal_local_file(state: State<AppState>, path: String) -> Result<(), String> {
    let file = files::resolve(&synced_root(&state)?, &path).map_err(err)?;
    tauri_plugin_opener::reveal_item_in_dir(file).map_err(err)
}

fn show_window(app: &AppHandle) {
    if let Some(w) = app.get_webview_window("main") {
        let _ = w.show();
        let _ = w.set_focus();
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
                db: db::Db::open(&dir.join("omni-sync.db"))?,
                connectors: connectors::registry(),
                syncing: AtomicBool::new(false),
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
            TrayIconBuilder::new()
                .icon(tray_icon)
                .icon_as_template(cfg!(target_os = "macos"))
                .tooltip("OmniSync")
                .menu(&menu)
                .on_menu_event(|app, event| match event.id.as_ref() {
                    "open" => show_window(app),
                    "sync" => {
                        let app = app.clone();
                        tauri::async_runtime::spawn(async move { run_sync(&app).await });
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

            // Scheduler: once the rule's interval has elapsed, ask the connector whether anything
            // changed and only then run a sync.
            let handle = app.handle().clone();
            tauri::async_runtime::spawn(async move {
                let mut last = Instant::now();
                // The rule as of the last fully successful sync. While it is unchanged, a
                // "no changes" answer from the connector is enough to skip the run.
                let mut settled: Option<String> = None;
                for tick in 0u64.. {
                    // The window checks for updates when it loads; this covers an app left
                    // running for days. It only announces: installing is the user's call.
                    if !cfg!(debug_assertions) && tick > 0 && tick % 360 == 0 {
                        if let Ok(Some(info)) = find_update(&handle).await {
                            let _ = handle.emit("update-available", info);
                        }
                    }
                    tokio::time::sleep(Duration::from_secs(60)).await;
                    let state = handle.state::<AppState>();
                    let Ok(rule) = state.db.get_rule() else { continue };
                    if rule.interval_minutes == 0 || last.elapsed() < Duration::from_secs(rule.interval_minutes * 60) {
                        continue;
                    }
                    last = Instant::now();
                    let snapshot = serde_json::to_string(&rule).ok();
                    if settled.is_some() && settled == snapshot {
                        if let Some(conn) = state.connectors.get(rule.source_type.as_str()) {
                            // On error fall through to a full sync, which reports the problem.
                            if matches!(conn.has_changes(&rule.folder_id).await, Ok(false)) {
                                tracing::debug!("no remote changes, skipping scheduled sync");
                                continue;
                            }
                        }
                    }
                    settled = match run_sync(&handle).await {
                        Ok(s) if s.failed == 0 => snapshot,
                        _ => None, // retry in full next time
                    };
                }
            });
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
            get_status,
            save_rule,
            gdrive_connect,
            gdrive_disconnect,
            sync_now,
            check_update,
            install_update,
            list_local_files,
            read_local_text,
            reveal_local_file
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
