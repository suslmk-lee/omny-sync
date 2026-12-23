//! Connector-agnostic sync engine: list → decide → download → record.

use std::{
    collections::HashSet,
    path::{Path, PathBuf},
};

use anyhow::{bail, Result};
use serde::Serialize;

use super::transcribe::{is_audio, summary_path, transcript_path, Transcriber};
use crate::{
    connectors::StorageConnector,
    db::{Db, Download},
    models::{sanitize, FileMetadata, SyncRule},
};

#[derive(Debug, Default, Clone, Serialize)]
pub struct Summary {
    pub downloaded: usize,
    pub skipped: usize,
    pub failed: usize,
    pub transcribed: usize,
    pub summarized: usize,
}

/// NotebookLM work still owed for one recording that is on disk.
struct Job {
    audio: PathBuf,
    transcript: bool,
    summary: bool,
}

fn job_for(audio: &Path, rule: &SyncRule) -> Option<Job> {
    if !rule.transcribe || !is_audio(audio) {
        return None;
    }
    let job = Job { audio: audio.to_path_buf(), transcript: !transcript_path(audio).exists(), summary: rule.summarize && !summary_path(audio).exists() };
    (job.transcript || job.summary).then_some(job)
}

/// What the engine reports while it runs; the app turns these into UI events.
pub enum Event<'a> {
    Info(String),
    Error(String),
    Progress { current: usize, total: usize, name: &'a str },
}

/// Local path (relative to the rule's folder) for each file, sanitized and collision-free.
/// Cloud folders may hold several files with the same name, and flattening adds more
/// collisions; later ones (by file id, so it is stable across runs) get the id appended.
fn plan_paths(files: &mut [FileMetadata], keep_hierarchy: bool) -> Vec<PathBuf> {
    files.sort_by(|a, b| a.id.cmp(&b.id));
    let mut taken = HashSet::new();
    files
        .iter()
        .map(|f| {
            let mut path = PathBuf::new();
            if keep_hierarchy {
                path.extend(f.rel_dir.split('/').filter(|c| !c.is_empty()).map(sanitize));
            }
            let name = sanitize(&f.name);
            let mut candidate = path.join(&name);
            // Compare case-insensitively: macOS and Windows filesystems would merge them.
            if !taken.insert(candidate.to_string_lossy().to_lowercase()) {
                let unique = match name.rsplit_once('.') {
                    Some((stem, ext)) if !stem.is_empty() => format!("{stem} ({}).{ext}", sanitize(&f.id)),
                    _ => format!("{name} ({})", sanitize(&f.id)),
                };
                candidate = path.join(unique);
                taken.insert(candidate.to_string_lossy().to_lowercase());
            }
            candidate
        })
        .collect()
}

/// Idempotency rule: skip only if we recorded this exact remote version at this exact path
/// and the local file is still there.
fn needs_download(prev: Option<&Download>, file: &FileMetadata, dest: &Path) -> bool {
    match prev {
        Some(p) => p.md5 != file.md5 || p.modified_time != file.modified_time || Path::new(&p.local_path) != dest || !dest.exists(),
        None => true,
    }
}

pub async fn run(db: &Db, source_type: &str, conn: &dyn StorageConnector, rule: &SyncRule, emit: &(dyn Fn(Event) + Send + Sync)) -> Result<Summary> {
    if rule.folder_id.trim().is_empty() || rule.local_path.trim().is_empty() {
        bail!("대상 폴더 ID와 로컬 저장 경로를 먼저 설정해 주세요");
    }
    let root = PathBuf::from(rule.local_path.trim());
    tokio::fs::create_dir_all(&root).await?;

    emit(Event::Info("파일 목록 조회 중...".into()));
    let mut files = conn.list_files(&rule.folder_id, &rule.filter).await?;
    let paths = plan_paths(&mut files, rule.keep_hierarchy);
    let total = files.len();
    emit(Event::Info(format!("대상 파일 {total}개")));

    let mut sum = Summary::default();
    // Recordings on disk that still lack a transcript or summary: fresh downloads, earlier
    // failures, and files downloaded before the options were switched on.
    let mut jobs = Vec::new();
    for (i, (file, rel)) in files.iter().zip(&paths).enumerate() {
        emit(Event::Progress { current: i + 1, total, name: &file.name });
        let dest = root.join(rel);
        if !needs_download(db.get_download(source_type, &file.id)?.as_ref(), file, &dest) {
            sum.skipped += 1;
            jobs.extend(job_for(&dest, rule));
            continue;
        }
        // Download next to the target and rename, so an interrupted run never leaves a
        // truncated file under the real name (or destroys the previous good copy).
        let tmp = PathBuf::from(format!("{}.part", dest.display()));
        let res: Result<()> = async {
            if let Some(dir) = dest.parent() {
                tokio::fs::create_dir_all(dir).await?;
            }
            conn.download_file(file, &tmp).await?;
            tokio::fs::rename(&tmp, &dest).await?;
            db.record_download(
                source_type,
                &file.id,
                &Download { md5: file.md5.clone(), modified_time: file.modified_time.clone(), local_path: dest.to_string_lossy().into_owned() },
            )
        }
        .await;
        match res {
            Ok(()) => {
                sum.downloaded += 1;
                emit(Event::Info(format!("다운로드 완료: {}", rel.display())));
                if rule.transcribe && is_audio(&dest) {
                    // A re-downloaded recording makes any old transcript and summary stale.
                    let _ = tokio::fs::remove_file(transcript_path(&dest)).await;
                    let _ = tokio::fs::remove_file(summary_path(&dest)).await;
                }
                jobs.extend(job_for(&dest, rule));
            }
            Err(e) => {
                let _ = tokio::fs::remove_file(&tmp).await;
                sum.failed += 1;
                emit(Event::Error(format!("다운로드 실패: {} :: {e:#}", rel.display())));
            }
        }
    }

    // NotebookLM work comes after all downloads, so it never delays getting the files.
    // Failures count as failed, which makes the scheduler come back for them.
    if !jobs.is_empty() {
        emit(Event::Info(format!("전사 · 요약 대상 {}개", jobs.len())));
        match Transcriber::connect().await {
            Err(e) => {
                sum.failed += jobs.len();
                emit(Event::Error(format!("전사 불가 :: {e:#}")));
            }
            Ok(t) => {
                let prompt = match rule.summary_prompt.trim() {
                    "" => crate::models::DEFAULT_SUMMARY_PROMPT,
                    p => p,
                };
                for (i, job) in jobs.iter().enumerate() {
                    let name = job.audio.strip_prefix(&root).unwrap_or(&job.audio).display().to_string();
                    let what = match (job.transcript, job.summary) {
                        (true, true) => "전사 · 요약",
                        (true, false) => "전사",
                        _ => "요약",
                    };
                    emit(Event::Progress { current: i + 1, total: jobs.len(), name: &format!("{what} 중 · {name}") });
                    let (txt, md) = (transcript_path(&job.audio), summary_path(&job.audio));
                    // With the transcript already there, summarize its text instead of re-uploading audio.
                    let upload = if job.transcript { &job.audio } else { &txt };
                    let res = t.process(upload, job.transcript.then_some(txt.as_path()), job.summary.then_some((md.as_path(), prompt))).await;
                    // Count what actually landed on disk: a failed summary still leaves the transcript.
                    sum.transcribed += usize::from(job.transcript && txt.exists());
                    sum.summarized += usize::from(job.summary && md.exists());
                    match res {
                        Ok(()) => emit(Event::Info(format!("{what} 완료: {name}"))),
                        Err(e) => {
                            sum.failed += 1;
                            emit(Event::Error(format!("{what} 실패: {name} :: {e:#}")));
                        }
                    }
                }
            }
        }
    }
    Ok(sum)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(id: &str, name: &str, dir: &str) -> FileMetadata {
        FileMetadata { id: id.into(), name: name.into(), rel_dir: dir.into(), mime_type: String::new(), size: None, md5: Some("m1".into()), modified_time: "t1".into(), export_mime: None }
    }

    #[test]
    fn paths_are_safe_and_unique() {
        let mut files = vec![file("b", "A.mp3", "x"), file("a", "a.mp3", "x"), file("c", "../evil", "../.."), file("d", "a.mp3", "y")];
        let kept = plan_paths(&mut files, true);
        assert_eq!(kept, ["x/a.mp3", "x/A (b).mp3", "_/_/.._evil", "y/a.mp3"].map(PathBuf::from));
        let flat = plan_paths(&mut files, false);
        assert_eq!(flat, ["a.mp3", "A (b).mp3", ".._evil", "a (d).mp3"].map(PathBuf::from));
    }

    #[test]
    fn idempotency() {
        let dir = std::env::temp_dir().join(format!("omni-sync-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let dest = dir.join("a.mp3");
        std::fs::write(&dest, b"x").unwrap();
        let f = file("a", "a.mp3", "");
        let rec = |md5: &str, t: &str, p: &Path| Download { md5: Some(md5.into()), modified_time: t.into(), local_path: p.to_string_lossy().into_owned() };

        assert!(needs_download(None, &f, &dest));
        assert!(!needs_download(Some(&rec("m1", "t1", &dest)), &f, &dest));
        assert!(needs_download(Some(&rec("m2", "t1", &dest)), &f, &dest)); // content changed
        assert!(needs_download(Some(&rec("m1", "t2", &dest)), &f, &dest)); // modified
        assert!(needs_download(Some(&rec("m1", "t1", &dir.join("old.mp3"))), &f, &dest)); // target moved
        std::fs::remove_file(&dest).unwrap();
        assert!(needs_download(Some(&rec("m1", "t1", &dest)), &f, &dest)); // local copy deleted
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
