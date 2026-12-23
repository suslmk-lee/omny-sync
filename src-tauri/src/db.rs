use std::{path::Path, sync::Mutex};

use anyhow::Result;
use rusqlite::{params, Connection, OptionalExtension};

use crate::models::SyncRule;

pub struct Download {
    pub md5: Option<String>,
    pub modified_time: String,
    pub local_path: String,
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
}

impl Recording {
    pub fn title(&self) -> Option<&str> {
        self.title_user.as_deref().or(self.title_ai.as_deref())
    }
}

pub struct Db(Mutex<Connection>);

impl Db {
    pub fn open(path: &Path) -> Result<Self> {
        let conn = Connection::open(path)?;
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS sync_rules (
                 id   INTEGER PRIMARY KEY,
                 rule TEXT NOT NULL            -- SyncRule as JSON
             );
             CREATE TABLE IF NOT EXISTS downloads (
                 source_type   TEXT NOT NULL,
                 file_id       TEXT NOT NULL,
                 md5           TEXT,
                 modified_time TEXT NOT NULL,
                 local_path    TEXT NOT NULL,
                 downloaded_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
                 PRIMARY KEY (source_type, file_id)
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
        Ok(Self(Mutex::new(conn)))
    }

    // the UI edits a single rule (id 1); the table already holds many, add list/delete when the UI does.
    pub fn get_rule(&self) -> Result<SyncRule> {
        let json: Option<String> = self.0.lock().unwrap()
            .query_row("SELECT rule FROM sync_rules WHERE id = 1", [], |r| r.get(0))
            .optional()?;
        Ok(json.and_then(|j| serde_json::from_str(&j).ok()).unwrap_or_default())
    }

    pub fn save_rule(&self, rule: &SyncRule) -> Result<()> {
        self.0.lock().unwrap().execute(
            "INSERT INTO sync_rules (id, rule) VALUES (?1, ?2) ON CONFLICT(id) DO UPDATE SET rule = ?2",
            params![rule.id, serde_json::to_string(rule)?],
        )?;
        Ok(())
    }

    pub fn get_download(&self, source_type: &str, file_id: &str) -> Result<Option<Download>> {
        Ok(self.0.lock().unwrap()
            .query_row(
                "SELECT md5, modified_time, local_path FROM downloads WHERE source_type = ?1 AND file_id = ?2",
                params![source_type, file_id],
                |r| Ok(Download { md5: r.get(0)?, modified_time: r.get(1)?, local_path: r.get(2)? }),
            )
            .optional()?)
    }

    pub fn record_download(&self, source_type: &str, file_id: &str, d: &Download) -> Result<()> {
        self.0.lock().unwrap().execute(
            "INSERT INTO downloads (source_type, file_id, md5, modified_time, local_path) VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT(source_type, file_id) DO UPDATE SET
                 md5 = ?3, modified_time = ?4, local_path = ?5, downloaded_at = CURRENT_TIMESTAMP",
            params![source_type, file_id, d.md5, d.modified_time, d.local_path],
        )?;
        Ok(())
    }

    pub fn recording(&self, local_path: &Path) -> Result<Recording> {
        Ok(self.0.lock().unwrap()
            .query_row(
                "SELECT title_ai, title_user, error FROM recordings WHERE local_path = ?1",
                params![local_path.to_string_lossy()],
                |r| Ok(Recording { title_ai: r.get(0)?, title_user: r.get(1)?, error: r.get(2)? }),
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
        self.set_recording("error", local_path, error)
    }

    /// The remote file id a local file was downloaded from; the stable id used by the API.
    pub fn file_id_for(&self, local_path: &Path) -> Result<Option<String>> {
        Ok(self.0.lock().unwrap()
            .query_row("SELECT file_id FROM downloads WHERE local_path = ?1", params![local_path.to_string_lossy()], |r| r.get(0))
            .optional()?)
    }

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
