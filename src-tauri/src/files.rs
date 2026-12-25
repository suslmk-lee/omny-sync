//! Read-only view of the synced folder for the UI.

use std::{
    collections::HashSet,
    path::{Path, PathBuf},
    time::UNIX_EPOCH,
};

use anyhow::{bail, Context, Result};
use serde::Serialize;

use crate::{
    core::{
        sync::job_for,
        transcribe::{is_audio, legacy_paths, summary_path, transcript_path},
    },
    db::Db,
    models::SyncRule,
};

#[derive(Serialize)]
pub struct LocalFile {
    /// Relative to the synced folder, `/`-separated.
    pub path: String,
    pub name: String,
    pub size: u64,
    /// Seconds since the Unix epoch.
    pub modified: u64,
    pub audio: bool,
    pub transcript: bool,
    pub summary: bool,
}

fn walk(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let path = entry.path();
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with('.') || name.ends_with(".part") {
            continue;
        }
        match entry.file_type() {
            Ok(t) if t.is_dir() => walk(&path, out),
            Ok(t) if t.is_file() => out.push(path),
            _ => {} // symlinks could lead outside the folder
        }
    }
}

/// Every file under `root`, newest first. Transcripts and summaries are not listed on
/// their own; they show up as flags on the recording they belong to.
pub fn list(root: &Path) -> Vec<LocalFile> {
    let mut paths = Vec::new();
    walk(root, &mut paths);
    let all: HashSet<&PathBuf> = paths.iter().collect();
    let sidecars: HashSet<PathBuf> = paths.iter().filter(|p| is_audio(p)).flat_map(|p| [transcript_path(p), summary_path(p)]).collect();

    let mut files: Vec<LocalFile> = paths
        .iter()
        .filter(|p| !sidecars.contains(*p))
        .filter_map(|p| {
            let meta = p.metadata().ok()?;
            let audio = is_audio(p);
            Some(LocalFile {
                path: p.strip_prefix(root).ok()?.components().map(|c| c.as_os_str().to_string_lossy()).collect::<Vec<_>>().join("/"),
                name: p.file_name()?.to_string_lossy().into_owned(),
                size: meta.len(),
                modified: meta.modified().ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map_or(0, |d| d.as_secs()),
                audio,
                transcript: audio && all.contains(&transcript_path(p)),
                summary: audio && all.contains(&summary_path(p)),
            })
        })
        .collect();
    files.sort_by(|a, b| b.modified.cmp(&a.modified).then_with(|| a.path.cmp(&b.path)));
    files
}

/// Move transcripts and summaries from the names used up to 0.1.7 (`memo.txt`) to the
/// current ones (`memo.m4a.txt`). A file the app downloaded is never touched: a `memo.txt`
/// that came from the cloud is somebody's document, not our transcript.
pub fn migrate_sidecars(root: &Path, db: &Db) -> usize {
    let mut paths = Vec::new();
    walk(root, &mut paths);
    let mut moved = 0;
    for audio in paths.iter().filter(|p| is_audio(p)) {
        let (old_txt, old_md) = legacy_paths(audio);
        for (old, new) in [(old_txt, transcript_path(audio)), (old_md, summary_path(audio))] {
            let ours = old.is_file() && !new.exists() && !matches!(db.item_for(&old), Ok(Some(_)) | Err(_));
            if ours && std::fs::rename(&old, &new).is_ok() {
                moved += 1;
            }
        }
    }
    moved
}

/// A listed file plus what the app knows about it: API id, title, and processing state.
#[derive(Serialize)]
pub struct Item {
    #[serde(flatten)]
    pub file: LocalFile,
    /// The rule whose folder the file is in; with `path` it identifies the file to the app.
    pub rule_id: i64,
    pub rule_name: String,
    /// App-internal id of the download; unique across rules. Absent for files the app didn't download.
    pub item_id: Option<i64>,
    /// The file's id at its storage provider; stable across local renames.
    pub id: Option<String>,
    pub title: Option<String>,
    pub title_ai: Option<String>,
    pub title_edited: bool,
    /// "processing", "failed", "pending", or nothing when there is nothing left to do.
    pub status: Option<&'static str>,
    pub error: Option<String>,
    /// Where this recording has been sent, or is waiting to be.
    pub deliveries: Vec<Sent>,
}

#[derive(Serialize)]
pub struct Sent {
    pub id: i64,
    pub destination_id: i64,
    pub status: String,
    pub sent_at: Option<i64>,
}

/// Every rule's folder as the UI and the API see it, newest first. `working` is the
/// recording being transcribed right now, if any.
pub fn library(db: &Db, rules: &[SyncRule], working: Option<&Path>) -> Vec<Item> {
    let mut sent: std::collections::HashMap<String, Vec<Sent>> = Default::default();
    for d in db.deliveries(5000).unwrap_or_default() {
        sent.entry(d.local_path).or_default().push(Sent { id: d.id, destination_id: d.destination_id, status: d.status, sent_at: d.sent_at });
    }
    let sent = std::cell::RefCell::new(sent);
    let mut items: Vec<Item> = rules
        .iter()
        .filter(|rule| !rule.local_path.trim().is_empty())
        .flat_map(|rule| {
            let root = Path::new(rule.local_path.trim());
            let sent = &sent;
            list(root).into_iter().map(move |file| {
                let abs = root.join(&file.path);
                let rec = db.recording(&abs).unwrap_or_default();
                let status = if working == Some(abs.as_path()) {
                    Some("processing")
                } else if job_for(&abs, rule, db).is_none() {
                    None
                } else if rec.error.is_some() {
                    Some("failed")
                } else {
                    Some("pending")
                };
                let item = db.item_for(&abs).ok().flatten();
                Item {
                    rule_id: rule.id,
                    rule_name: rule.display_name(),
                    item_id: item.as_ref().map(|i| i.id),
                    id: item.map(|i| i.remote_id),
                    title: rec.title().map(str::to_owned),
                    title_edited: rec.title_user.is_some(),
                    title_ai: rec.title_ai,
                    error: rec.error.filter(|_| status == Some("failed")),
                    status,
                    deliveries: sent.borrow_mut().remove(abs.to_string_lossy().as_ref()).unwrap_or_default(),
                    file,
                }
            })
        })
        .collect();
    items.sort_by(|a, b| b.file.modified.cmp(&a.file.modified).then_with(|| a.file.path.cmp(&b.file.path)));
    items
}

/// Where a search found its words.
#[derive(Serialize)]
pub struct Hit {
    pub rule_id: i64,
    pub path: String,
    /// "transcript" or "summary".
    pub found_in: &'static str,
    /// The words around the first match.
    pub snippet: String,
}

/// The text around byte offset `at`, trimmed to whole characters.
fn snippet(text: &str, at: usize, len: usize) -> String {
    let start = text[..at].char_indices().rev().nth(24).map_or(0, |(i, _)| i);
    let end = text[at + len..].char_indices().nth(40).map_or(text.len(), |(i, _)| at + len + i);
    let body = text[start..end].split_whitespace().collect::<Vec<_>>().join(" ");
    format!("{}{body}{}", if start > 0 { "…" } else { "" }, if end < text.len() { "…" } else { "" })
}

/// Recordings whose summary or transcript contains `query` (case-insensitive).
// Reads every transcript on each search: fine for thousands of recordings; an SQLite FTS
// index is the next step if a library ever outgrows that.
pub fn search(rules: &[SyncRule], query: &str) -> Vec<Hit> {
    let needle = query.trim().to_lowercase();
    if needle.chars().count() < 2 {
        return Vec::new();
    }
    let mut hits = Vec::new();
    for rule in rules.iter().filter(|r| !r.local_path.trim().is_empty()) {
        let root = Path::new(rule.local_path.trim());
        for file in list(root).into_iter().filter(|f| f.audio) {
            let audio = root.join(&file.path);
            let found = [("summary", summary_path(&audio)), ("transcript", transcript_path(&audio))].into_iter().find_map(|(found_in, path)| {
                let text = std::fs::read_to_string(path).ok()?;
                // Lowercasing can change byte lengths, so match on the lowered text and cut
                // the snippet from it too.
                let lowered = text.to_lowercase();
                let at = lowered.find(&needle)?;
                Some((found_in, snippet(&lowered, at, needle.len())))
            });
            if let Some((found_in, snippet)) = found {
                hits.push(Hit { rule_id: rule.id, path: file.path, found_in, snippet });
            }
        }
    }
    hits
}

/// Turn a path the UI sent into a real one, refusing anything that escapes `root`.
pub fn resolve(root: &Path, rel: &str) -> Result<PathBuf> {
    let real_root = root.canonicalize().context("동기화 폴더를 찾을 수 없습니다. 드라이브가 연결되어 있는지 확인해 주세요.")?;
    let real = root.join(rel).canonicalize().context("파일을 찾을 수 없습니다")?;
    if !real.starts_with(&real_root) || Path::new(rel).components().any(|c| !matches!(c, std::path::Component::Normal(_))) {
        bail!("동기화 폴더 밖의 파일입니다");
    }
    // Checked against the real location, but returned the way sync spells it (the database
    // is keyed by that), which differs when the folder is reached through a symlink.
    Ok(root.join(rel))
}

/// Text to show for a listed file: its transcript, its summary, or (for plain text files) itself.
pub fn read_text(root: &Path, rel: &str, kind: &str) -> Result<String> {
    let file = resolve(root, rel)?;
    let target = match kind {
        "transcript" => transcript_path(&file),
        "summary" => summary_path(&file),
        _ if matches!(file.extension().and_then(|e| e.to_str()), Some("txt" | "md")) => file,
        _ => bail!("미리 볼 수 없는 형식입니다"),
    };
    if target.metadata().context("파일을 찾을 수 없습니다")?.len() > 5 * 1024 * 1024 {
        bail!("파일이 너무 큽니다 (5MB 초과)");
    }
    Ok(std::fs::read_to_string(&target)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lists_recordings_with_their_sidecars_and_blocks_escapes() {
        let base = std::env::temp_dir().join(format!("omni-sync-files-{}", std::process::id()));
        let root = base.join("root");
        std::fs::create_dir_all(root.join("sub")).unwrap();
        for (name, body) in [("a.m4a", "x"), ("a.m4a.txt", "전사"), ("a.m4a.summary.md", "요약"), ("sub/b.mp3", "x"), ("notes.txt", "메모"), (".hidden", "x"), ("c.m4a.part", "x")] {
            std::fs::write(root.join(name), body).unwrap();
        }
        std::fs::write(base.join("secret.txt"), "비밀").unwrap();

        let files = list(&root);
        let mut names: Vec<_> = files.iter().map(|f| (f.path.as_str(), f.transcript, f.summary)).collect();
        names.sort();
        assert_eq!(names, [("a.m4a", true, true), ("notes.txt", false, false), ("sub/b.mp3", false, false)]);

        assert_eq!(read_text(&root, "a.m4a", "transcript").unwrap(), "전사");
        assert_eq!(read_text(&root, "a.m4a", "summary").unwrap(), "요약");
        assert_eq!(read_text(&root, "notes.txt", "self").unwrap(), "메모");
        assert!(read_text(&root, "a.m4a", "self").is_err()); // not text
        assert!(read_text(&root, "sub/b.mp3", "transcript").is_err()); // none yet
        assert!(read_text(&root, "../secret.txt", "self").is_err());
        assert!(resolve(&root, "/etc/hosts").is_err());
        std::fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn search_finds_words_inside_summaries_and_transcripts() {
        let root = std::env::temp_dir().join(format!("omni-sync-search-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        for (name, body) in [
            ("a.m4a", "x"),
            ("a.m4a.txt", "안녕하세요 모두 모이셨으니 시작하겠습니다. 오늘 회의에서는 다음 주 금요일 배포 일정을 확정했습니다. 테스트는 수요일까지 마치고 목요일에는 문서를 정리한 뒤 최종 점검을 진행합니다."),
            ("a.m4a.summary.md", "**한 줄 요약**\n출시 일정을 정한 Weekly 회의"),
            ("b.m4a", "x"),
            ("b.m4a.txt", "점심 메뉴 이야기"),
            ("notes.txt", "배포 메모"), // not a recording
        ] {
            std::fs::write(root.join(name), body).unwrap();
        }
        let rules = [SyncRule { id: 7, local_path: root.to_string_lossy().into_owned(), ..Default::default() }];

        let hits = search(&rules, "배포");
        assert_eq!(hits.len(), 1);
        assert_eq!((hits[0].rule_id, hits[0].path.as_str(), hits[0].found_in), (7, "a.m4a", "transcript"));
        let snippet = &hits[0].snippet;
        assert!(snippet.contains("금요일 배포 일정") && snippet.starts_with('…') && snippet.ends_with('…'), "{snippet}");
        assert!(snippet.chars().count() < 80, "{snippet}");
        assert_eq!(search(&rules, "안녕하세요")[0].snippet.chars().next(), Some('안')); // at the very start: no leading ellipsis
        assert_eq!(search(&rules, "weekly")[0].found_in, "summary"); // case-insensitive, summary first
        assert!(search(&rules, "없는말").is_empty());
        assert!(search(&rules, "회").is_empty()); // too short to be useful
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn old_sidecars_move_to_new_names_but_downloaded_files_stay() {
        use crate::db::Download;
        let root = std::env::temp_dir().join(format!("omni-sync-migrate-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        for name in ["a.m4a", "a.txt", "a.summary.md", "b.m4a", "b.txt", "c.mp3", "c.m4a", "c.txt", "d.m4a", "d.txt", "d.m4a.txt"] {
            std::fs::write(root.join(name), name).unwrap();
        }
        let db = Db::open(&root.join(".test.db")).unwrap();
        // b.txt is a real document downloaded from the cloud.
        db.record_download(1, "idB", &Download { md5: None, modified_time: "t".into(), local_path: root.join("b.txt").to_string_lossy().into_owned() }).unwrap();

        assert_eq!(migrate_sidecars(&root, &db), 3); // a.txt, a.summary.md, c.txt (to one of the two c's)
        let has = |n: &str| root.join(n).exists();
        assert!(has("a.m4a.txt") && has("a.m4a.summary.md") && !has("a.txt") && !has("a.summary.md"));
        assert!(has("b.txt") && !has("b.m4a.txt")); // downloaded file left alone
        assert!(!has("c.txt") && (has("c.mp3.txt") ^ has("c.m4a.txt"))); // exactly one owner
        assert_eq!(std::fs::read_to_string(root.join("d.m4a.txt")).unwrap(), "d.m4a.txt"); // never overwritten
        assert!(has("d.txt"));
        assert_eq!(migrate_sidecars(&root, &db), 0); // idempotent
        std::fs::remove_dir_all(&root).unwrap();
    }
}
