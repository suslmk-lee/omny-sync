use serde::{Deserialize, Serialize};

/// A remote file as reported by a connector. Names are raw (unsanitized);
/// the sync engine sanitizes them before touching the filesystem.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FileMetadata {
    pub id: String,
    pub name: String,
    /// Folder path relative to the rule's root folder, `/`-separated, "" for the root.
    pub rel_dir: String,
    pub mime_type: String,
    pub size: Option<u64>,
    pub md5: Option<String>,
    pub modified_time: String,
    /// Set when the file is a cloud-only document that must be exported to this MIME type.
    pub export_mime: Option<String>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ExportFormat {
    /// Docs → docx, Sheets → xlsx, Slides → pptx
    #[default]
    Office,
    Pdf,
    Skip,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct FileFilter {
    /// Allowed extensions without the dot; empty = all.
    pub extensions: Vec<String>,
    /// 0 = unlimited.
    pub max_size_mb: u64,
    pub exclude: Vec<String>,
    // `export` is a Google Drive option; it sits here until a second provider shows which
    // options are really shared.
    /// Only files added or modified within the last N days; 0 = all.
    pub recent_days: u64,
    pub export: ExportFormat,
}

impl FileFilter {
    /// `changed` is when the file was last added or modified, as an RFC 3339 UTC
    /// timestamp ("2026-12-20T01:02:03Z"); empty = unknown, which passes.
    pub fn matches(&self, rel_path: &str, size: Option<u64>, changed: &str) -> bool {
        if self.recent_days > 0 && !changed.is_empty() {
            let cutoff = time::OffsetDateTime::now_utc() - time::Duration::days(self.recent_days.min(36_500) as i64);
            // Same format and zone on both sides, so string order is time order.
            if cutoff.format(&time::format_description::well_known::Rfc3339).is_ok_and(|c| changed < c.as_str()) {
                return false;
            }
        }
        let path = rel_path.to_lowercase();
        let name = path.rsplit('/').next().unwrap_or(&path);
        let ext = name.rsplit_once('.').map(|(_, e)| e).unwrap_or("");
        let norm = |s: &str| s.trim().trim_start_matches('.').to_lowercase();
        let exts: Vec<String> = self.extensions.iter().map(|e| norm(e)).filter(|e| !e.is_empty()).collect();
        if !exts.is_empty() && !exts.iter().any(|e| e == ext) {
            return false;
        }
        if self.max_size_mb > 0 && size.is_some_and(|s| s > self.max_size_mb * 1024 * 1024) {
            return false;
        }
        // exclude is a case-insensitive substring match on the relative path; swap in the `glob` crate if real patterns are needed.
        !self.exclude.iter().map(|p| p.trim().to_lowercase()).any(|p| !p.is_empty() && path.contains(&p))
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct SyncRule {
    /// 0 = not saved yet.
    pub id: i64,
    /// Shown in lists; empty falls back to the local folder's name.
    pub name: String,
    /// The storage account this rule reads from.
    pub account_id: i64,
    /// Disabled rules are kept but never run.
    pub enabled: bool,
    /// Where to read from, in the provider's terms: for Google Drive a folder ID or URL.
    pub folder_id: String,
    pub local_path: String,
    /// true = mirror subfolders locally; false = flatten everything into `local_path`.
    pub keep_hierarchy: bool,
    /// 0 = manual sync only.
    pub interval_minutes: u64,
    /// Write a `.txt` transcript next to each audio file (via NotebookLM).
    pub transcribe: bool,
    /// Also write a `.summary.md` next to each transcribed audio file.
    pub summarize: bool,
    /// A file the user deleted locally stays deleted, instead of being downloaded again.
    pub keep_deleted: bool,
    pub filter: FileFilter,
}

pub const DEFAULT_SUMMARY_PROMPT: &str = "이 녹음의 내용을 한국어로 요약해 주세요.\n형식: 한 줄 요약, 핵심 내용 3~5개 항목, 결정 사항과 할 일(있는 경우만).";

impl SyncRule {
    /// Name to show: the user's, or the local folder's.
    pub fn display_name(&self) -> String {
        match self.name.trim() {
            "" => std::path::Path::new(self.local_path.trim()).file_name().map_or_else(|| format!("규칙 {}", self.id), |n| n.to_string_lossy().into_owned()),
            name => name.to_owned(),
        }
    }
}

impl Default for SyncRule {
    fn default() -> Self {
        Self {
            id: 0,
            name: String::new(),
            account_id: 1,
            enabled: true,
            folder_id: String::new(),
            local_path: String::new(),
            keep_hierarchy: true,
            interval_minutes: 0,
            transcribe: false,
            summarize: false,
            keep_deleted: false,
            filter: FileFilter::default(),
        }
    }
}

/// Make one remote name safe as a single local path component (no separators, no `.`/`..`).
pub fn sanitize(name: &str) -> String {
    let s: String = name
        .chars()
        .map(|c| if c.is_control() || r#"/\:*?"<>|"#.contains(c) { '_' } else { c })
        .collect();
    let s = s.trim().trim_end_matches('.');
    if s.is_empty() { "_".into() } else { s.into() }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitize_blocks_traversal() {
        assert_eq!(sanitize(".."), "_");
        assert_eq!(sanitize("."), "_");
        assert_eq!(sanitize("../../etc/passwd"), ".._.._etc_passwd");
        assert_eq!(sanitize("a:b?.mp3"), "a_b_.mp3");
        assert_eq!(sanitize("회의록.m4a"), "회의록.m4a");
    }

    #[test]
    fn filter_matches() {
        let f = FileFilter { extensions: vec![".MP3".into(), "wav".into()], max_size_mb: 1, exclude: vec!["Draft".into()], ..Default::default() };
        assert!(f.matches("a/song.mp3", Some(10), ""));
        assert!(f.matches("song.WAV", None, ""));
        assert!(!f.matches("song.txt", Some(10), ""));
        assert!(!f.matches("song.mp3", Some(2 * 1024 * 1024), ""));
        assert!(!f.matches("drafts/song.mp3", Some(10), ""));
        assert!(FileFilter::default().matches("anything", Some(u64::MAX), ""));

        let recent = FileFilter { recent_days: 3, ..Default::default() };
        let days_ago = |d| (time::OffsetDateTime::now_utc() - time::Duration::days(d)).format(&time::format_description::well_known::Rfc3339).unwrap();
        assert!(recent.matches("a", None, &days_ago(2)));
        assert!(!recent.matches("a", None, &days_ago(4)));
        assert!(!recent.matches("a", None, "2020-01-01T00:00:00.000Z"));
        assert!(recent.matches("a", None, "")); // unknown date is not dropped
        assert!(FileFilter::default().matches("a", None, "2020-01-01T00:00:00.000Z"));
    }
}
