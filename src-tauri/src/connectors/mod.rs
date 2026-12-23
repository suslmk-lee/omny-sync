pub mod gdrive;

use std::{collections::HashMap, path::Path, sync::Arc};

use anyhow::Result;
use async_trait::async_trait;
use serde::Serialize;

use crate::models::{FileFilter, FileMetadata};

/// How an account looks from the outside. Reading it touches the OS keychain.
#[derive(Default, Serialize)]
pub struct AccountInfo {
    /// Signed in and usable.
    pub connected: bool,
    /// Who is signed in (an email address, typically).
    pub identity: Option<String>,
    /// The connection form has been filled in before.
    pub configured: bool,
}

#[async_trait]
pub trait StorageConnector: Send + Sync {
    fn info(&self) -> AccountInfo;
    /// Store what the user typed into the provider's connection form (`Provider::fields`).
    /// Empty values keep what is already stored.
    fn configure(&self, fields: &HashMap<String, String>) -> Result<()>;
    /// Run the interactive sign-in flow and persist the resulting credentials.
    async fn authenticate(&self) -> Result<()>;
    /// Forget stored credentials and any cached tokens.
    async fn sign_out(&self) -> Result<()>;
    /// List every file under `folder_id` (recursively) that passes `filter`.
    async fn list_files(&self, folder_id: &str, filter: &FileFilter) -> Result<Vec<FileMetadata>>;
    /// Cheap check for the scheduler: could anything under `folder_id` have changed since
    /// the last `list_files`? Connectors without a change feed keep the default (always yes).
    async fn has_changes(&self, _folder_id: &str) -> Result<bool> {
        Ok(true)
    }
    /// Write the file's content to `dest_path`. Takes the full metadata (not just the id)
    /// because cloud-only documents need their export type.
    async fn download_file(&self, file: &FileMetadata, dest_path: &Path) -> Result<()>;
}

/// One input of a provider's connection form.
#[derive(Clone, Serialize)]
pub struct Field {
    pub key: &'static str,
    pub label: &'static str,
    pub secret: bool,
}

/// What the UI needs to offer a storage provider without knowing anything about it.
#[derive(Clone, Serialize)]
pub struct Provider {
    pub id: &'static str,
    pub name: &'static str,
    /// False for providers that are planned but not built yet.
    pub available: bool,
    /// What to enter before signing in.
    pub fields: &'static [Field],
    pub setup_hint: &'static str,
    /// How this provider calls the place a rule reads from, and what to type there.
    pub location_label: &'static str,
    pub location_hint: &'static str,
}

/// The one place a new storage backend is registered: describe it here and build it in `create`.
pub fn providers() -> Vec<Provider> {
    let planned = |id, name| Provider { id, name, available: false, fields: &[], setup_hint: "", location_label: "", location_hint: "" };
    vec![
        Provider {
            id: "gdrive",
            name: "Google Drive",
            available: true,
            fields: &[
                Field { key: "client_id", label: "OAuth 클라이언트 ID", secret: false },
                Field { key: "client_secret", label: "OAuth 클라이언트 Secret", secret: true },
            ],
            setup_hint: "Google Cloud Console에서 Drive API를 켜고, OAuth 클라이언트(유형: 데스크톱 앱)를 만들어 ID와 Secret을 입력하세요. 이미 연결한 Google 계정이 있으면 비워 두어도 됩니다.",
            location_label: "Drive 폴더 ID 또는 URL",
            location_hint: "https://drive.google.com/drive/folders/…",
        },
        planned("dropbox", "Dropbox"),
        planned("onedrive", "OneDrive"),
        planned("s3", "Amazon S3"),
    ]
}

/// A connector bound to one account. Each account gets its own instance, so tokens and
/// change cursors never mix.
pub fn create(provider: &str, account_id: i64) -> Option<Arc<dyn StorageConnector>> {
    match provider {
        "gdrive" => Some(Arc::new(gdrive::GDrive::new(account_id))),
        _ => None,
    }
}
