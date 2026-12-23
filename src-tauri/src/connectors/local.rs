//! A folder on this machine as a source: anything a desktop sync client (Dropbox, OneDrive,
//! iCloud Drive) keeps on disk, an external drive, a network share. No sign-in involved.

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
};

use anyhow::{bail, Context, Result};
use async_trait::async_trait;
use time::{format_description::well_known::Rfc3339, OffsetDateTime};

use super::{AccountInfo, StorageConnector};
use crate::models::{FileFilter, FileMetadata};

pub struct LocalFolder;

/// Every regular file under `dir`, skipping hidden entries and symlinks (which could loop
/// or lead somewhere unrelated).
fn walk(dir: &Path, out: &mut Vec<PathBuf>) -> std::io::Result<()> {
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        if entry.file_name().to_string_lossy().starts_with('.') {
            continue;
        }
        let kind = entry.file_type()?;
        if kind.is_dir() {
            // An unreadable subfolder shouldn't hide everything else.
            let _ = walk(&entry.path(), out);
        } else if kind.is_file() {
            out.push(entry.path());
        }
    }
    Ok(())
}

fn list(root: &Path, filter: &FileFilter) -> Result<Vec<FileMetadata>> {
    let mut paths = Vec::new();
    walk(root, &mut paths).with_context(|| format!("폴더를 읽을 수 없습니다: {}", root.display()))?;
    Ok(paths
        .into_iter()
        .filter_map(|path| {
            let meta = path.metadata().ok()?;
            let rel = path.strip_prefix(root).ok()?;
            let parts: Vec<String> = rel.components().map(|c| c.as_os_str().to_string_lossy().into_owned()).collect();
            let (name, dirs) = parts.split_last()?;
            let modified_time = meta.modified().ok().and_then(|t| OffsetDateTime::from(t).format(&Rfc3339).ok()).unwrap_or_default();
            filter.matches(&parts.join("/"), Some(meta.len()), &modified_time).then(|| FileMetadata {
                // The absolute path is the id: unique, and all `download_file` needs.
                id: path.to_string_lossy().into_owned(),
                name: name.clone(),
                rel_dir: dirs.join("/"),
                mime_type: String::new(),
                size: Some(meta.len()),
                md5: None,
                modified_time,
                export_mime: None,
            })
        })
        .collect())
}

#[async_trait]
impl StorageConnector for LocalFolder {
    fn info(&self) -> AccountInfo {
        AccountInfo { connected: true, identity: None, configured: true }
    }

    fn configure(&self, _fields: &HashMap<String, String>) -> Result<()> {
        Ok(())
    }

    async fn authenticate(&self) -> Result<()> {
        Ok(())
    }

    async fn sign_out(&self) -> Result<()> {
        Ok(())
    }

    async fn list_files(&self, folder_id: &str, filter: &FileFilter) -> Result<Vec<FileMetadata>> {
        let root = PathBuf::from(folder_id.trim());
        if !root.is_absolute() {
            bail!("가져올 폴더를 선택해 주세요");
        }
        let filter = filter.clone();
        tokio::task::spawn_blocking(move || list(&root, &filter)).await?
    }

    async fn download_file(&self, file: &FileMetadata, dest_path: &Path) -> Result<()> {
        tokio::fs::copy(&file.id, dest_path).await.with_context(|| format!("복사하지 못했습니다: {}", file.id))?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn lists_and_copies_like_any_other_storage() {
        let base = std::env::temp_dir().join(format!("omni-sync-local-{}", std::process::id()));
        let src = base.join("src");
        std::fs::create_dir_all(src.join("회의/2026")).unwrap();
        for (name, body) in [("a.m4a", "aaa"), ("회의/2026/b.m4a", "bb"), ("회의/notes.txt", "n"), (".DS_Store", "x")] {
            std::fs::write(src.join(name), body).unwrap();
        }
        let conn = LocalFolder;
        let mut all = conn.list_files(src.to_str().unwrap(), &FileFilter::default()).await.unwrap();
        all.sort_by(|a, b| a.id.cmp(&b.id));
        let seen: Vec<_> = all.iter().map(|f| (f.rel_dir.as_str(), f.name.as_str(), f.size)).collect();
        assert_eq!(seen, [("", "a.m4a", Some(3)), ("회의/2026", "b.m4a", Some(2)), ("회의", "notes.txt", Some(1))]);
        assert!(all.iter().all(|f| !f.modified_time.is_empty()));

        let only_audio = conn.list_files(src.to_str().unwrap(), &FileFilter { extensions: vec!["m4a".into()], exclude: vec!["2026".into()], ..Default::default() }).await.unwrap();
        assert_eq!(only_audio.len(), 1);

        let dest = base.join("out.m4a");
        conn.download_file(&all[1], &dest).await.unwrap();
        assert_eq!(std::fs::read_to_string(&dest).unwrap(), "bb");
        assert!(conn.list_files("relative/path", &FileFilter::default()).await.is_err());
        assert!(conn.list_files(base.join("missing").to_str().unwrap(), &FileFilter::default()).await.is_err());
        std::fs::remove_dir_all(&base).unwrap();
    }
}
