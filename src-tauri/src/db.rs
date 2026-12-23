use std::{path::Path, sync::Mutex};

use anyhow::Result;
use rusqlite::{params, Connection, OptionalExtension};

use crate::models::SyncRule;

pub struct Download {
    pub md5: Option<String>,
    pub modified_time: String,
    pub local_path: String,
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
}
