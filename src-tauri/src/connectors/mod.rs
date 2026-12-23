pub mod gdrive;

use std::{collections::HashMap, path::Path, sync::Arc};

use anyhow::Result;
use async_trait::async_trait;

use crate::models::{FileFilter, FileMetadata};

#[async_trait]
pub trait StorageConnector: Send + Sync {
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

/// The one place a new storage backend is registered; `SyncRule.source_type` is the key.
pub fn registry() -> HashMap<&'static str, Arc<dyn StorageConnector>> {
    HashMap::from([("gdrive", Arc::new(gdrive::GDrive::default()) as Arc<dyn StorageConnector>)])
}
