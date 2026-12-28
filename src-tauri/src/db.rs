use std::{path::Path, sync::Mutex};

use anyhow::{Context, Result};
use rusqlite::{params, Connection, OptionalExtension};
use serde::Serialize;

use crate::models::SyncRule;

/// What was downloaded for one remote file under one rule.
#[derive(Clone)]
pub struct Download {
    pub md5: Option<String>,
    pub modified_time: String,
    pub local_path: String,
}

/// A downloaded file as other parts of the app refer to it.
pub struct ItemRef {
    /// App-internal id; unique across rules and accounts.
    pub id: i64,
    /// The file's id at its storage provider.
    pub remote_id: String,
    /// When the provider says the file was last modified (RFC 3339 for the built-in providers).
    pub modified_time: String,
}

/// A storage account the user connected. Its secrets live in the OS keychain.
#[derive(Clone, Serialize)]
pub struct Account {
    pub id: i64,
    pub provider: String,
    pub label: String,
}

#[derive(Serialize)]
pub struct Activity {
    pub id: i64,
    /// UTC, "YYYY-MM-DD HH:MM:SS".
    pub at: String,
    pub level: String,
    pub message: String,
}

/// App-side metadata for a recording, keyed by the audio file's local path.
#[derive(Default, Clone)]
pub struct Recording {
    /// Title suggested by the AI; kept even after the user overrides it, so it can be restored.
    pub title_ai: Option<String>,
    /// Title typed by the user; wins over `title_ai` and is never overwritten by the app.
    pub title_user: Option<String>,
    /// Why the last transcription/summary attempt failed, if it did.
    pub error: Option<String>,
    /// Unix time before which the app won't retry this recording by itself. Each failure
    /// doubles the wait (30 minutes up to a day), so one that NotebookLM keeps rejecting
    /// isn't uploaded again on every sync.
    pub retry_at: Option<i64>,
}

#[derive(serde::Serialize)]
pub struct ChatMessage {
    /// "user" or "assistant".
    pub role: String,
    pub text: String,
    pub at: i64,
}

#[derive(serde::Serialize)]
pub struct Chat {
    /// "none" (not started), "open", or "closed" (its notebook was deleted; no more questions).
    pub state: &'static str,
    #[serde(skip)]
    pub notebook: Option<String>,
    pub messages: Vec<ChatMessage>,
    /// The question NotebookLM is answering right now, if any (filled in by the app).
    pub asking: Option<String>,
}

impl Recording {
    pub fn title(&self) -> Option<&str> {
        self.title_user.as_deref().or(self.title_ai.as_deref())
    }
}

pub struct Db(Mutex<Connection>);

/// Schema version this build reads and writes (`PRAGMA user_version`).
const SCHEMA: i64 = 5;

/// Somewhere results are sent to. Its secret (webhook URL, password) lives in the OS keychain.
#[derive(Clone, Serialize)]
pub struct Destination {
    pub id: i64,
    /// "slack" or "email".
    pub kind: String,
    pub name: String,
    pub enabled: bool,
    /// Kind-specific settings and routing, as JSON (`deliver::Config`).
    pub config: String,
}

/// One recording's trip to one destination. There is at most one per pair, which is what
/// keeps anything from being sent twice by accident.
#[derive(Clone, Serialize)]
pub struct Delivery {
    pub id: i64,
    pub destination_id: i64,
    pub local_path: String,
    /// pending (waiting for approval or for the next send round), sending, sent,
    /// failed (will be retried), stopped (needs the user), unknown (interrupted mid-send), skipped.
    pub status: String,
    pub attempts: i64,
    pub last_error: Option<String>,
    /// Unix seconds.
    pub updated_at: i64,
    pub sent_at: Option<i64>,
    /// What the destination said about a successful send, when it says anything.
    pub note: Option<String>,
}

fn has_table(conn: &Connection, name: &str) -> Result<bool> {
    Ok(conn.query_row("SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?1", params![name], |_| Ok(())).optional()?.is_some())
}

/// Version 0 (up to app 0.1.8) knew one Google Drive account and one rule. Version 1 adds
/// accounts, rule-scoped download records with an internal id, and a persistent activity log.
fn migrate_to_v1(conn: &mut Connection, existed: bool) -> Result<()> {
    let tx = conn.transaction()?;
    tx.execute_batch(
        "CREATE TABLE IF NOT EXISTS accounts (
             id       INTEGER PRIMARY KEY,
             provider TEXT NOT NULL,
             label    TEXT NOT NULL
         );
         CREATE TABLE IF NOT EXISTS items (
             id            INTEGER PRIMARY KEY AUTOINCREMENT,
             rule_id       INTEGER NOT NULL,
             remote_id     TEXT NOT NULL,
             md5           TEXT,
             modified_time TEXT NOT NULL,
             local_path    TEXT NOT NULL,
             downloaded_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
             UNIQUE (rule_id, remote_id)
         );
         CREATE INDEX IF NOT EXISTS items_local_path ON items (local_path);
         CREATE TABLE IF NOT EXISTS activity (
             id      INTEGER PRIMARY KEY AUTOINCREMENT,
             at      TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
             level   TEXT NOT NULL,
             message TEXT NOT NULL
         );",
    )?;
    if has_table(&tx, "downloads")? {
        tx.execute_batch(
            "INSERT OR IGNORE INTO items (rule_id, remote_id, md5, modified_time, local_path, downloaded_at)
                 SELECT 1, file_id, md5, modified_time, local_path, downloaded_at FROM downloads;
             DROP TABLE downloads;",
        )?;
    }
    // Version 0 had exactly one Google Drive account; it becomes account 1 and keeps using
    // the same keychain entry, so nobody has to sign in again.
    if existed {
        tx.execute("INSERT OR IGNORE INTO accounts (id, provider, label) VALUES (1, 'gdrive', 'Google Drive')", [])?;
    }
    let old_rule: Option<String> = tx.query_row("SELECT rule FROM sync_rules WHERE id = 1", [], |r| r.get(0)).optional()?;
    if let Some(json) = old_rule {
        // The summary instruction used to be per rule; it is one app-wide setting now.
        let prompt = serde_json::from_str::<serde_json::Value>(&json).ok().and_then(|v| v["summary_prompt"].as_str().map(str::to_owned));
        if let Some(prompt) = prompt.filter(|p| !p.trim().is_empty()) {
            tx.execute("INSERT OR IGNORE INTO settings (key, value) VALUES ('summary_prompt', ?1)", params![prompt])?;
        }
    }
    tx.execute_batch("PRAGMA user_version = 1")?;
    tx.commit()?;
    Ok(())
}

/// Version 2 adds destinations and the record of what was sent where.
fn migrate_to_v2(conn: &mut Connection) -> Result<()> {
    conn.execute_batch(
        "BEGIN;
         CREATE TABLE IF NOT EXISTS destinations (
             id      INTEGER PRIMARY KEY AUTOINCREMENT,
             kind    TEXT NOT NULL,
             name    TEXT NOT NULL,
             enabled INTEGER NOT NULL DEFAULT 1,
             config  TEXT NOT NULL
         );
         CREATE TABLE IF NOT EXISTS deliveries (
             id             INTEGER PRIMARY KEY AUTOINCREMENT,
             destination_id INTEGER NOT NULL,
             local_path     TEXT NOT NULL,
             status         TEXT NOT NULL,
             attempts       INTEGER NOT NULL DEFAULT 0,
             last_error     TEXT,
             updated_at     INTEGER NOT NULL DEFAULT (unixepoch()),
             sent_at        INTEGER,
             UNIQUE (destination_id, local_path)
         );
         PRAGMA user_version = 2;
         COMMIT;",
    )?;
    Ok(())
}

impl Db {
    pub fn open(path: &Path) -> Result<Self> {
        let existed = path.exists();
        let mut conn = Connection::open(path)?;
        let version: i64 = conn.query_row("PRAGMA user_version", [], |r| r.get(0))?;
        if version > SCHEMA {
            anyhow::bail!("이 데이터는 더 새로운 버전의 앱이 만든 것입니다. 앱을 업데이트해 주세요.");
        }
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS sync_rules (
                 id   INTEGER PRIMARY KEY,
                 rule TEXT NOT NULL            -- SyncRule as JSON
             );
             CREATE TABLE IF NOT EXISTS recordings (
                 local_path TEXT PRIMARY KEY,
                 title_ai   TEXT,
                 title_user TEXT,
                 error      TEXT
             );
             CREATE TABLE IF NOT EXISTS settings (
                 key   TEXT PRIMARY KEY,
                 value TEXT NOT NULL
             );",
        )?;
        if version < SCHEMA && existed {
            // Keep the pre-migration data next to the database, in case anything goes wrong.
            let backup = path.with_extension(format!("db.v{version}.bak"));
            if !backup.exists() {
                conn.execute("VACUUM INTO ?1", params![backup.to_string_lossy()]).context("이전 데이터 백업 실패")?;
            }
        }
        if version < 1 {
            migrate_to_v1(&mut conn, existed).context("데이터 구조 변경 실패")?;
        }
        if version < 2 {
            migrate_to_v2(&mut conn).context("데이터 구조 변경 실패")?;
        }
        if version < 3 {
            // Version 3: a destination's answer to a successful send is kept with the delivery.
            conn.execute_batch("BEGIN; ALTER TABLE deliveries ADD COLUMN note TEXT; PRAGMA user_version = 3; COMMIT;").context("데이터 구조 변경 실패")?;
        }
        if version < 4 {
            // Version 4: how often and when a recording last failed, to space out its retries.
            conn.execute_batch("BEGIN; ALTER TABLE recordings ADD COLUMN failures INTEGER NOT NULL DEFAULT 0; ALTER TABLE recordings ADD COLUMN failed_at INTEGER; PRAGMA user_version = 4; COMMIT;")
                .context("데이터 구조 변경 실패")?;
        }
        if version < 5 {
            // Version 5: follow-up questions about a recording, and the NotebookLM notebook
            // (`chat_notebook`) that holds its transcript while the conversation is open.
            conn.execute_batch(
                "BEGIN;
                 ALTER TABLE recordings ADD COLUMN chat_notebook TEXT;
                 ALTER TABLE recordings ADD COLUMN chat_closed INTEGER NOT NULL DEFAULT 0;
                 CREATE TABLE chats (
                     id         INTEGER PRIMARY KEY AUTOINCREMENT,
                     local_path TEXT NOT NULL,
                     role       TEXT NOT NULL,          -- 'user' or 'assistant'
                     text       TEXT NOT NULL,
                     at         INTEGER NOT NULL DEFAULT (unixepoch())
                 );
                 CREATE INDEX chats_local_path ON chats (local_path);
                 PRAGMA user_version = 5;
                 COMMIT;",
            )
            .context("데이터 구조 변경 실패")?;
        }
        // A send that was cut off (crash, quit) may or may not have gone out. Don't guess:
        // leave it for the user to look at instead of sending it again.
        conn.execute("UPDATE deliveries SET status = 'unknown', last_error = '전송 도중 앱이 종료되어 결과를 알 수 없습니다' WHERE status = 'sending'", [])?;
        Ok(Self(Mutex::new(conn)))
    }

    // ---- Rules ---------------------------------------------------------------------------

    pub fn rules(&self) -> Result<Vec<SyncRule>> {
        let conn = self.0.lock().unwrap();
        let mut stmt = conn.prepare("SELECT id, rule FROM sync_rules ORDER BY id")?;
        let rows = stmt.query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)))?;
        let mut rules = Vec::new();
        for row in rows {
            let (id, json) = row?;
            // A row that no longer parses is skipped, never replaced by defaults: saving a
            // default rule over it would silently lose the user's settings.
            match serde_json::from_str::<SyncRule>(&json) {
                Ok(rule) => rules.push(SyncRule { id, ..rule }),
                Err(e) => tracing::error!("동기화 규칙 {id}를 읽을 수 없습니다: {e}"),
            }
        }
        Ok(rules)
    }

    pub fn rule(&self, id: i64) -> Result<SyncRule> {
        self.rules()?.into_iter().find(|r| r.id == id).with_context(|| format!("동기화 규칙 {id}가 없습니다"))
    }

    /// Insert (`id` 0) or update a rule; returns its id.
    pub fn save_rule(&self, rule: &SyncRule) -> Result<i64> {
        let conn = self.0.lock().unwrap();
        if rule.id == 0 {
            conn.execute("INSERT INTO sync_rules (rule) VALUES (?1)", params![serde_json::to_string(rule)?])?;
            let id = conn.last_insert_rowid();
            conn.execute("UPDATE sync_rules SET rule = ?2 WHERE id = ?1", params![id, serde_json::to_string(&SyncRule { id, ..rule.clone() })?])?;
            Ok(id)
        } else {
            conn.execute(
                "INSERT INTO sync_rules (id, rule) VALUES (?1, ?2) ON CONFLICT(id) DO UPDATE SET rule = ?2",
                params![rule.id, serde_json::to_string(rule)?],
            )?;
            Ok(rule.id)
        }
    }

    /// Forget a rule and its download records. Files on disk stay.
    pub fn delete_rule(&self, id: i64) -> Result<()> {
        let conn = self.0.lock().unwrap();
        conn.execute("DELETE FROM items WHERE rule_id = ?1", params![id])?;
        conn.execute("DELETE FROM sync_rules WHERE id = ?1", params![id])?;
        Ok(())
    }

    // ---- Accounts ------------------------------------------------------------------------

    pub fn accounts(&self) -> Result<Vec<Account>> {
        let conn = self.0.lock().unwrap();
        let mut stmt = conn.prepare("SELECT id, provider, label FROM accounts ORDER BY id")?;
        let rows = stmt.query_map([], |r| Ok(Account { id: r.get(0)?, provider: r.get(1)?, label: r.get(2)? }))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn account(&self, id: i64) -> Result<Account> {
        self.accounts()?.into_iter().find(|a| a.id == id).with_context(|| format!("계정 {id}가 없습니다"))
    }

    pub fn add_account(&self, provider: &str, label: &str) -> Result<i64> {
        let conn = self.0.lock().unwrap();
        conn.execute("INSERT INTO accounts (provider, label) VALUES (?1, ?2)", params![provider, label])?;
        Ok(conn.last_insert_rowid())
    }

    pub fn delete_account(&self, id: i64) -> Result<()> {
        self.0.lock().unwrap().execute("DELETE FROM accounts WHERE id = ?1", params![id])?;
        Ok(())
    }

    // ---- Downloaded items ----------------------------------------------------------------

    pub fn get_download(&self, rule_id: i64, remote_id: &str) -> Result<Option<Download>> {
        Ok(self.0.lock().unwrap()
            .query_row(
                "SELECT md5, modified_time, local_path FROM items WHERE rule_id = ?1 AND remote_id = ?2",
                params![rule_id, remote_id],
                |r| Ok(Download { md5: r.get(0)?, modified_time: r.get(1)?, local_path: r.get(2)? }),
            )
            .optional()?)
    }

    pub fn record_download(&self, rule_id: i64, remote_id: &str, d: &Download) -> Result<()> {
        self.0.lock().unwrap().execute(
            "INSERT INTO items (rule_id, remote_id, md5, modified_time, local_path) VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT(rule_id, remote_id) DO UPDATE SET
                 md5 = ?3, modified_time = ?4, local_path = ?5, downloaded_at = CURRENT_TIMESTAMP",
            params![rule_id, remote_id, d.md5, d.modified_time, d.local_path],
        )?;
        Ok(())
    }

    /// A downloaded file moved: its title and delivery history follow it.
    pub fn move_path(&self, from: &Path, to: &Path) -> Result<()> {
        let conn = self.0.lock().unwrap();
        let (from, to) = (from.to_string_lossy(), to.to_string_lossy());
        // Nothing is at `to` any more (the caller checked): what the app still holds about
        // that path is about a file that is gone.
        conn.execute("DELETE FROM recordings WHERE local_path = ?1", params![to])?;
        conn.execute("DELETE FROM deliveries WHERE local_path = ?1", params![to])?;
        conn.execute("UPDATE recordings SET local_path = ?2 WHERE local_path = ?1", params![from, to])?;
        conn.execute("UPDATE deliveries SET local_path = ?2 WHERE local_path = ?1", params![from, to])?;
        conn.execute("DELETE FROM chats WHERE local_path = ?1", params![to])?;
        conn.execute("UPDATE chats SET local_path = ?2 WHERE local_path = ?1", params![from, to])?;
        Ok(())
    }

    /// The download record behind a local file, if the app downloaded it.
    pub fn item_for(&self, local_path: &Path) -> Result<Option<ItemRef>> {
        Ok(self.0.lock().unwrap()
            .query_row("SELECT id, remote_id, modified_time FROM items WHERE local_path = ?1 ORDER BY id LIMIT 1", params![local_path.to_string_lossy()], |r| {
                Ok(ItemRef { id: r.get(0)?, remote_id: r.get(1)?, modified_time: r.get(2)? })
            })
            .optional()?)
    }

    // ---- Recording metadata --------------------------------------------------------------

    pub fn recording(&self, local_path: &Path) -> Result<Recording> {
        Ok(self.0.lock().unwrap()
            .query_row(
                "SELECT title_ai, title_user, error, failed_at + MIN(86400, 1800 * (1 << MIN(failures - 1, 6))) FROM recordings WHERE local_path = ?1",
                params![local_path.to_string_lossy()],
                |r| Ok(Recording { title_ai: r.get(0)?, title_user: r.get(1)?, error: r.get(2)?, retry_at: r.get(3)? }),
            )
            .optional()?
            .unwrap_or_default())
    }

    fn set_recording(&self, column: &'static str, local_path: &Path, value: Option<&str>) -> Result<()> {
        // `column` only ever comes from the three callers below.
        self.0.lock().unwrap().execute(
            &format!("INSERT INTO recordings (local_path, {column}) VALUES (?1, ?2) ON CONFLICT(local_path) DO UPDATE SET {column} = ?2"),
            params![local_path.to_string_lossy(), value],
        )?;
        Ok(())
    }

    pub fn set_title_ai(&self, local_path: &Path, title: Option<&str>) -> Result<()> {
        self.set_recording("title_ai", local_path, title)
    }

    pub fn set_title_user(&self, local_path: &Path, title: Option<&str>) -> Result<()> {
        self.set_recording("title_user", local_path, title)
    }

    pub fn set_error(&self, local_path: &Path, error: Option<&str>) -> Result<()> {
        self.set_recording("error", local_path, error)?;
        if error.is_none() {
            self.0.lock().unwrap().execute("UPDATE recordings SET failures = 0, failed_at = NULL WHERE local_path = ?1", params![local_path.to_string_lossy()])?;
        }
        Ok(())
    }

    /// The recording itself could not be processed (as opposed to the engine being
    /// unreachable): `error` is why. Pushes its next automatic retry further out.
    pub fn set_failure(&self, local_path: &Path, error: &str) -> Result<()> {
        self.set_recording("error", local_path, Some(error))?;
        self.0.lock().unwrap().execute("UPDATE recordings SET failures = failures + 1, failed_at = unixepoch() WHERE local_path = ?1", params![local_path.to_string_lossy()])?;
        Ok(())
    }

    // ---- Follow-up questions -------------------------------------------------------------

    /// The conversation about a recording: where it stands and what has been said.
    pub fn chat(&self, local_path: &Path) -> Result<Chat> {
        let conn = self.0.lock().unwrap();
        let path = local_path.to_string_lossy();
        let (notebook, closed): (Option<String>, bool) =
            conn.query_row("SELECT chat_notebook, chat_closed FROM recordings WHERE local_path = ?1", params![path], |r| Ok((r.get(0)?, r.get(1)?))).optional()?.unwrap_or_default();
        let mut stmt = conn.prepare("SELECT role, text, at FROM chats WHERE local_path = ?1 ORDER BY id")?;
        let messages = stmt.query_map(params![path], |r| Ok(ChatMessage { role: r.get(0)?, text: r.get(1)?, at: r.get(2)? }))?.collect::<rusqlite::Result<_>>()?;
        Ok(Chat { state: if closed { "closed" } else if notebook.is_some() { "open" } else { "none" }, notebook, messages, asking: None })
    }

    pub fn add_chat_message(&self, local_path: &Path, role: &str, text: &str) -> Result<()> {
        self.0.lock().unwrap().execute("INSERT INTO chats (local_path, role, text) VALUES (?1, ?2, ?3)", params![local_path.to_string_lossy(), role, text])?;
        Ok(())
    }

    /// Remember the notebook a recording's conversation lives in.
    pub fn open_chat(&self, local_path: &Path, notebook: &str) -> Result<()> {
        self.set_recording("chat_notebook", local_path, Some(notebook))
    }

    /// The notebook is gone: the conversation stays readable, but is over for good.
    pub fn close_chat(&self, local_path: &Path) -> Result<()> {
        self.set_recording("chat_notebook", local_path, None)?;
        self.0.lock().unwrap().execute("UPDATE recordings SET chat_closed = 1 WHERE local_path = ?1", params![local_path.to_string_lossy()])?;
        Ok(())
    }

    // ---- Activity log --------------------------------------------------------------------

    /// Append to the activity log, keeping only the most recent 2,000 entries.
    pub fn add_activity(&self, level: &str, message: &str) -> Result<()> {
        let conn = self.0.lock().unwrap();
        conn.execute("INSERT INTO activity (level, message) VALUES (?1, ?2)", params![level, message])?;
        conn.execute("DELETE FROM activity WHERE id <= (SELECT MAX(id) FROM activity) - 2000", [])?;
        Ok(())
    }

    /// The latest `limit` entries, oldest first.
    pub fn activity(&self, limit: u32) -> Result<Vec<Activity>> {
        let conn = self.0.lock().unwrap();
        let mut stmt = conn.prepare("SELECT id, at, level, message FROM (SELECT * FROM activity ORDER BY id DESC LIMIT ?1) ORDER BY id")?;
        let rows = stmt.query_map(params![limit], |r| Ok(Activity { id: r.get(0)?, at: r.get(1)?, level: r.get(2)?, message: r.get(3)? }))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    // ---- Destinations and deliveries ------------------------------------------------------

    pub fn destinations(&self) -> Result<Vec<Destination>> {
        let conn = self.0.lock().unwrap();
        let mut stmt = conn.prepare("SELECT id, kind, name, enabled, config FROM destinations ORDER BY id")?;
        let rows = stmt.query_map([], |r| Ok(Destination { id: r.get(0)?, kind: r.get(1)?, name: r.get(2)?, enabled: r.get(3)?, config: r.get(4)? }))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn destination(&self, id: i64) -> Result<Destination> {
        self.destinations()?.into_iter().find(|d| d.id == id).with_context(|| format!("전송 대상 {id}가 없습니다"))
    }

    /// Insert (`id` 0) or update; returns the id.
    pub fn save_destination(&self, d: &Destination) -> Result<i64> {
        let conn = self.0.lock().unwrap();
        if d.id == 0 {
            conn.execute("INSERT INTO destinations (kind, name, enabled, config) VALUES (?1, ?2, ?3, ?4)", params![d.kind, d.name, d.enabled, d.config])?;
            Ok(conn.last_insert_rowid())
        } else {
            conn.execute("UPDATE destinations SET name = ?2, enabled = ?3, config = ?4 WHERE id = ?1", params![d.id, d.name, d.enabled, d.config])?;
            Ok(d.id)
        }
    }

    pub fn delete_destination(&self, id: i64) -> Result<()> {
        let conn = self.0.lock().unwrap();
        conn.execute("DELETE FROM deliveries WHERE destination_id = ?1", params![id])?;
        conn.execute("DELETE FROM destinations WHERE id = ?1", params![id])?;
        Ok(())
    }

    const DELIVERY: &'static str = "SELECT id, destination_id, local_path, status, attempts, last_error, updated_at, sent_at, note FROM deliveries";

    fn delivery_row(r: &rusqlite::Row) -> rusqlite::Result<Delivery> {
        Ok(Delivery { id: r.get(0)?, destination_id: r.get(1)?, local_path: r.get(2)?, status: r.get(3)?, attempts: r.get(4)?, last_error: r.get(5)?, updated_at: r.get(6)?, sent_at: r.get(7)?, note: r.get(8)? })
    }

    /// The most recently touched deliveries, newest first.
    pub fn deliveries(&self, limit: u32) -> Result<Vec<Delivery>> {
        let conn = self.0.lock().unwrap();
        let mut stmt = conn.prepare(&format!("{} ORDER BY updated_at DESC, id DESC LIMIT ?1", Self::DELIVERY))?;
        let rows = stmt.query_map(params![limit], Self::delivery_row)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn delivery(&self, id: i64) -> Result<Delivery> {
        self.0.lock().unwrap().query_row(&format!("{} WHERE id = ?1", Self::DELIVERY), params![id], Self::delivery_row).optional()?.context("전송 기록이 없습니다")
    }

    /// Make sure a delivery exists for this pair and return its id. An existing one is left
    /// exactly as it is, whatever its status: that is the duplicate protection.
    /// Returns the delivery's id and whether it was newly queued (false: it already existed).
    pub fn queue_delivery(&self, destination_id: i64, local_path: &Path) -> Result<(i64, bool)> {
        let conn = self.0.lock().unwrap();
        let path = local_path.to_string_lossy();
        let new = conn.execute("INSERT OR IGNORE INTO deliveries (destination_id, local_path, status) VALUES (?1, ?2, 'pending')", params![destination_id, path])? > 0;
        Ok((conn.query_row("SELECT id FROM deliveries WHERE destination_id = ?1 AND local_path = ?2", params![destination_id, path], |r| r.get(0))?, new))
    }

    /// Stop offering a destination's waiting deliveries. They stay in the history, where each
    /// can still be sent by hand.
    pub fn skip_pending(&self, destination_id: i64) -> Result<()> {
        self.0.lock().unwrap().execute("UPDATE deliveries SET status = 'skipped', updated_at = unixepoch() WHERE destination_id = ?1 AND status = 'pending'", params![destination_id])?;
        Ok(())
    }

    /// Record how a delivery stands now. `attempted` counts a send attempt.
    pub fn set_delivery(&self, id: i64, status: &str, error: Option<&str>, attempted: bool) -> Result<()> {
        self.0.lock().unwrap().execute(
            "UPDATE deliveries SET status = ?2, last_error = ?3, attempts = attempts + ?4, updated_at = unixepoch(),
                 sent_at = CASE WHEN ?2 = 'sent' THEN unixepoch() ELSE sent_at END
             WHERE id = ?1",
            params![id, status, error, attempted as i64],
        )?;
        Ok(())
    }

    /// Keep what the destination answered to the send that just succeeded.
    pub fn set_delivery_note(&self, id: i64, note: Option<&str>) -> Result<()> {
        self.0.lock().unwrap().execute("UPDATE deliveries SET note = ?2 WHERE id = ?1", params![id, note])?;
        Ok(())
    }

    // ---- Settings ------------------------------------------------------------------------

    pub fn get_setting(&self, key: &str) -> Result<Option<String>> {
        Ok(self.0.lock().unwrap().query_row("SELECT value FROM settings WHERE key = ?1", params![key], |r| r.get(0)).optional()?)
    }

    pub fn set_setting(&self, key: &str, value: &str) -> Result<()> {
        self.0.lock().unwrap().execute(
            "INSERT INTO settings (key, value) VALUES (?1, ?2) ON CONFLICT(key) DO UPDATE SET value = ?2",
            params![key, value],
        )?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A database exactly as app 0.1.8 left it migrates without losing anything.
    #[test]
    fn version_0_data_survives_migration() {
        let dir = std::env::temp_dir().join(format!("omni-sync-db-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("omni-sync.db");
        {
            let conn = Connection::open(&path).unwrap();
            conn.execute_batch(
                r#"CREATE TABLE sync_rules (id INTEGER PRIMARY KEY, rule TEXT NOT NULL);
                   CREATE TABLE downloads (source_type TEXT NOT NULL, file_id TEXT NOT NULL, md5 TEXT, modified_time TEXT NOT NULL,
                       local_path TEXT NOT NULL, downloaded_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP, PRIMARY KEY (source_type, file_id));
                   CREATE TABLE recordings (local_path TEXT PRIMARY KEY, title_ai TEXT, title_user TEXT, error TEXT);
                   CREATE TABLE settings (key TEXT PRIMARY KEY, value TEXT NOT NULL);
                   INSERT INTO sync_rules VALUES (1, '{"id":1,"source_type":"gdrive","folder_id":"F1","local_path":"/v","keep_hierarchy":true,
                       "interval_minutes":5,"transcribe":true,"summarize":true,"summary_prompt":"내 지시문","filter":{"recent_days":7}}');
                   INSERT INTO downloads (source_type, file_id, md5, modified_time, local_path) VALUES ('gdrive', 'idA', 'm', 't', '/v/a.m4a');
                   INSERT INTO recordings VALUES ('/v/a.m4a', 'AI 제목', '내 제목', NULL);
                   INSERT INTO settings VALUES ('api', '{"enabled":true,"port":47615}');"#,
            )
            .unwrap();
        }

        let db = Db::open(&path).unwrap();
        assert!(dir.join("omni-sync.db.v0.bak").exists());
        assert!(!dir.join("omni-sync.db.v1.bak").exists()); // one backup per upgrade, from where it started
        let rules = db.rules().unwrap();
        assert_eq!(rules.len(), 1);
        let r = &rules[0];
        assert_eq!((r.id, r.account_id, r.enabled, r.folder_id.as_str(), r.interval_minutes, r.transcribe, r.filter.recent_days), (1, 1, true, "F1", 5, true, 7));
        let accounts = db.accounts().unwrap();
        assert_eq!((accounts.len(), accounts[0].id, accounts[0].provider.as_str()), (1, 1, "gdrive"));
        assert_eq!(db.get_download(1, "idA").unwrap().unwrap().local_path, "/v/a.m4a");
        assert_eq!(db.item_for(Path::new("/v/a.m4a")).unwrap().unwrap().remote_id, "idA");
        assert_eq!(db.recording(Path::new("/v/a.m4a")).unwrap().title(), Some("내 제목"));
        assert_eq!(db.get_setting("summary_prompt").unwrap().as_deref(), Some("내 지시문"));
        assert!(db.get_setting("api").unwrap().is_some());
        drop(db);

        // Opening again changes nothing; new rules and accounts get fresh ids.
        let db = Db::open(&path).unwrap();
        assert_eq!(db.rules().unwrap().len(), 1);
        let id = db.save_rule(&SyncRule { name: "둘째".into(), ..Default::default() }).unwrap();
        assert_eq!((id, db.rule(id).unwrap().name), (2, "둘째".to_string()));
        // The same remote file under another rule is its own record.
        db.record_download(2, "idA", &Download { md5: None, modified_time: "t".into(), local_path: "/w/a.m4a".into() }).unwrap();
        assert_ne!(db.item_for(Path::new("/w/a.m4a")).unwrap().unwrap().id, db.item_for(Path::new("/v/a.m4a")).unwrap().unwrap().id);
        db.delete_rule(2).unwrap();
        assert!(db.get_download(2, "idA").unwrap().is_none() && db.get_download(1, "idA").unwrap().is_some());

        for i in 0..2005 {
            db.add_activity("info", &format!("m{i}")).unwrap();
        }
        let log = db.activity(5000).unwrap();
        assert_eq!((log.len(), log.last().unwrap().message.as_str()), (2000, "m2004"));

        // A recording that fails waits longer before each automatic retry; success clears that.
        let rec = Path::new("/v/retry.m4a");
        db.set_error(rec, Some("엔진 연결 실패")).unwrap();
        assert_eq!(db.recording(rec).unwrap().retry_at, None);
        db.set_failure(rec, "거부됨").unwrap();
        let first = db.recording(rec).unwrap().retry_at.unwrap();
        db.set_failure(rec, "거부됨").unwrap();
        assert!(db.recording(rec).unwrap().retry_at.unwrap() >= first + 1800);
        db.set_error(rec, None).unwrap();
        assert_eq!(db.recording(rec).unwrap().retry_at, None);

        // Follow-up questions: open, then closed for good; what was said stays and follows a move.
        assert_eq!(db.chat(rec).unwrap().state, "none");
        db.open_chat(rec, "nb1").unwrap();
        db.add_chat_message(rec, "user", "질문").unwrap();
        db.add_chat_message(rec, "assistant", "답").unwrap();
        let chat = db.chat(rec).unwrap();
        assert_eq!((chat.state, chat.notebook.as_deref(), chat.messages.len()), ("open", Some("nb1"), 2));
        db.move_path(rec, Path::new("/v/moved.m4a")).unwrap();
        db.close_chat(Path::new("/v/moved.m4a")).unwrap();
        let chat = db.chat(Path::new("/v/moved.m4a")).unwrap();
        assert_eq!((chat.state, chat.notebook, chat.messages[1].text.as_str()), ("closed", None, "답"));

        // Deliveries: one per (destination, recording), and an interrupted send is never retried blindly.
        let dest = db.save_destination(&Destination { id: 0, kind: "slack".into(), name: "팀 채널".into(), enabled: true, config: "{}".into() }).unwrap();
        let (a, new) = db.queue_delivery(dest, Path::new("/v/a.m4a")).unwrap();
        assert!(new);
        db.set_delivery(a, "sent", None, true).unwrap();
        assert_eq!(db.queue_delivery(dest, Path::new("/v/a.m4a")).unwrap(), (a, false)); // same row, still sent
        db.set_delivery_note(a, Some("자동 분류 → 프로젝트 A")).unwrap();
        let sent = db.delivery(a).unwrap();
        assert_eq!((sent.status.as_str(), sent.attempts, sent.sent_at.is_some(), sent.note.as_deref()), ("sent", 1, true, Some("자동 분류 → 프로젝트 A")));
        let b = db.queue_delivery(dest, Path::new("/v/b.m4a")).unwrap().0;
        db.set_delivery(b, "sending", None, false).unwrap();
        drop(db);
        let db = Db::open(&path).unwrap();
        assert_eq!(db.delivery(b).unwrap().status, "unknown");
        // Turning a destination automatic leaves what was waiting unsent.
        let c = db.queue_delivery(dest, Path::new("/v/c.m4a")).unwrap().0;
        db.skip_pending(dest).unwrap();
        assert_eq!((db.delivery(c).unwrap().status.as_str(), db.delivery(a).unwrap().status.as_str()), ("skipped", "sent"));
        db.delete_destination(dest).unwrap();
        assert!(db.deliveries(10).unwrap().is_empty());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Migrates a copy of a real database: `OMNISYNC_TEST_DB=/path/to/omni-sync.db cargo test real_db -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn real_db_copy_migrates() {
        let source = std::env::var("OMNISYNC_TEST_DB").expect("set OMNISYNC_TEST_DB");
        let dir = std::env::temp_dir().join(format!("omni-sync-db-real-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("omni-sync.db");
        std::fs::copy(&source, &path).unwrap();
        let count = |conn: &Connection, table: &str| conn.query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |r| r.get::<_, i64>(0)).unwrap_or(-1);
        let before = Connection::open(&path).unwrap();
        let (downloads, recordings) = (count(&before, "downloads"), count(&before, "recordings"));
        drop(before);

        let db = Db::open(&path).unwrap();
        let conn = db.0.lock().unwrap();
        println!("downloads {downloads} -> items {}, recordings {recordings} -> {}", count(&conn, "items"), count(&conn, "recordings"));
        assert!(downloads < 0 || count(&conn, "items") == downloads);
        assert_eq!(count(&conn, "recordings"), recordings);
        drop(conn);
        let rules = db.rules().unwrap();
        println!("rules {}, accounts {}, prompt set: {}", rules.len(), db.accounts().unwrap().len(), db.get_setting("summary_prompt").unwrap().is_some());
        for r in &rules {
            println!("rule {} account {} enabled {} interval {} transcribe {} summarize {}", r.id, r.account_id, r.enabled, r.interval_minutes, r.transcribe, r.summarize);
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn fresh_database_starts_empty() {
        let dir = std::env::temp_dir().join(format!("omni-sync-db-new-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let db = Db::open(&dir.join("omni-sync.db")).unwrap();
        assert!(db.rules().unwrap().is_empty() && db.accounts().unwrap().is_empty());
        assert!(!dir.join("omni-sync.db.v0.bak").exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
