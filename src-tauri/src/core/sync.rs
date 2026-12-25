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
pub struct Job {
    pub audio: PathBuf,
    pub transcript: bool,
    pub summary: bool,
    pub title: bool,
}

/// What is missing for `audio` under `rule`: fresh downloads, earlier failures, and files
/// downloaded before the options were switched on all end up here.
pub fn job_for(audio: &Path, rule: &SyncRule, db: &Db) -> Option<Job> {
    if !rule.transcribe || !is_audio(audio) {
        return None;
    }
    let job = Job {
        audio: audio.to_path_buf(),
        transcript: !transcript_path(audio).exists(),
        summary: rule.summarize && !summary_path(audio).exists(),
        // A title the user typed makes an AI one unnecessary.
        title: db.recording(audio).is_ok_and(|r| r.title().is_none()),
    };
    (job.transcript || job.summary || job.title).then_some(job)
}

/// What the engine reports while it runs; the app turns these into UI events.
pub enum Event<'a> {
    Info(String),
    Error(String),
    Progress { current: usize, total: usize, name: &'a str },
    /// The recording NotebookLM is working on right now, or `None` once it is done.
    Working(Option<&'a Path>),
    /// A summary was just written for this recording.
    Summarized(&'a Path),
    /// Whether the transcription engine could be reached: `Some(why)` when it could not.
    Engine(Option<String>),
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

/// Ending of a download in progress; hidden, and unlikely to be anybody else's file.
const PARTIAL: &str = ".omnisync-part";

/// Remove downloads cut short by quitting the app or losing power. Nothing else is running
/// in this folder now: the app does one thing at a time.
fn sweep_partials(dir: &Path) {
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let path = entry.path();
        match entry.file_type() {
            Ok(t) if t.is_dir() => sweep_partials(&path),
            Ok(t) if t.is_file() && entry.file_name().to_string_lossy().ends_with(PARTIAL) => drop(std::fs::remove_file(&path)),
            _ => {}
        }
    }
}

/// Idempotency rule: skip only if we recorded this exact remote version at this exact path
/// and the local file is still there.
fn needs_download(prev: Option<&Download>, file: &FileMetadata, dest: &Path, keep_deleted: bool) -> bool {
    match prev {
        // With `keep_deleted`, a missing local copy of a version we already fetched means the
        // user removed it on purpose. A new remote version still comes down.
        Some(p) => p.md5 != file.md5 || p.modified_time != file.modified_time || Path::new(&p.local_path) != dest || (!keep_deleted && !dest.exists()),
        None => true,
    }
}

/// Bring one rule's local folder up to date, then run the NotebookLM work it calls for.
/// `prompt` is the app-wide summary instruction.
pub async fn run(db: &Db, conn: &dyn StorageConnector, rule: &SyncRule, prompt: &str, emit: &(dyn Fn(Event) + Send + Sync)) -> Result<Summary> {
    if rule.folder_id.trim().is_empty() || rule.local_path.trim().is_empty() {
        bail!("대상 폴더 ID와 로컬 저장 경로를 먼저 설정해 주세요");
    }
    let root = PathBuf::from(rule.local_path.trim());
    tokio::fs::create_dir_all(&root).await?;

    sweep_partials(&root);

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
        if !needs_download(db.get_download(rule.id, &file.id)?.as_ref(), file, &dest, rule.keep_deleted) {
            sum.skipped += 1;
            if dest.exists() {
                jobs.extend(job_for(&dest, rule, db));
            }
            continue;
        }
        // Download next to the target and rename, so an interrupted run never leaves a
        // truncated file under the real name (or destroys the previous good copy).
        let tmp = dest.with_file_name(format!(".{}{PARTIAL}", dest.file_name().unwrap_or_default().to_string_lossy()));
        let res: Result<()> = async {
            if let Some(dir) = dest.parent() {
                tokio::fs::create_dir_all(dir).await?;
            }
            conn.download_file(file, &tmp).await?;
            tokio::fs::rename(&tmp, &dest).await?;
            db.record_download(
                rule.id,
                &file.id,
                &Download { md5: file.md5.clone(), modified_time: file.modified_time.clone(), local_path: dest.to_string_lossy().into_owned() },
            )
        }
        .await;
        match res {
            Ok(()) => {
                sum.downloaded += 1;
                emit(Event::Info(format!("다운로드 완료: {}", rel.display())));
                if is_audio(&dest) {
                    // A re-downloaded recording makes its transcript, summary and AI title stale,
                    // whether or not transcription is switched on right now.
                    discard(db, &dest).await;
                }
                jobs.extend(job_for(&dest, rule, db));
            }
            Err(e) => {
                let _ = tokio::fs::remove_file(&tmp).await;
                sum.failed += 1;
                emit(Event::Error(format!("다운로드 실패: {} :: {e:#}", rel.display())));
            }
        }
    }

    // NotebookLM work comes after all downloads, so it never delays getting the files.
    run_jobs(db, rule, prompt, &jobs, emit, &mut sum).await;
    Ok(sum)
}

/// Throw away results generated from an older version of `audio`. The user's own title stays.
async fn discard(db: &Db, audio: &Path) {
    let _ = tokio::fs::remove_file(transcript_path(audio)).await;
    let _ = tokio::fs::remove_file(summary_path(audio)).await;
    let _ = db.set_title_ai(audio, None);
    let _ = db.set_error(audio, None);
}

/// Transcribe, summarize and title `jobs` one at a time. Failures are counted in
/// `sum.failed` (which makes the scheduler come back) and remembered per recording.
pub async fn run_jobs(db: &Db, rule: &SyncRule, prompt: &str, jobs: &[Job], emit: &(dyn Fn(Event) + Send + Sync), sum: &mut Summary) {
    if jobs.is_empty() {
        return;
    }
    emit(Event::Info(format!("전사 · 요약 대상 {}개", jobs.len())));
    let t = match Transcriber::connect().await {
        Ok(t) => t,
        Err(e) => {
            sum.failed += jobs.len();
            for job in jobs {
                let _ = db.set_error(&job.audio, Some(&format!("{e:#}")));
            }
            emit(Event::Error(format!("전사 불가 :: {e:#}")));
            emit(Event::Engine(Some(format!("{e:#}"))));
            emit(Event::Working(None));
            return;
        }
    };
    emit(Event::Engine(None));
    let root = Path::new(rule.local_path.trim());
    let prompt = match prompt.trim() {
        "" => crate::models::DEFAULT_SUMMARY_PROMPT,
        p => p,
    };
    for (i, job) in jobs.iter().enumerate() {
        let name = job.audio.strip_prefix(root).unwrap_or(&job.audio).display().to_string();
        let what = match (job.transcript, job.summary) {
            (true, true) => "전사 · 요약",
            (true, false) => "전사",
            (false, true) => "요약",
            (false, false) => "제목 생성",
        };
        emit(Event::Progress { current: i + 1, total: jobs.len(), name: &format!("{what} 중 · {name}") });
        emit(Event::Working(Some(&job.audio)));
        let (txt, md) = (transcript_path(&job.audio), summary_path(&job.audio));
        // With the transcript already there, work from its text instead of re-uploading audio.
        let upload = if job.transcript { &job.audio } else { &txt };
        let res = t.process(upload, job.transcript.then_some(txt.as_path()), job.summary.then_some((md.as_path(), prompt)), job.title).await;
        // Count what actually landed on disk: a failed summary still leaves the transcript.
        sum.transcribed += usize::from(job.transcript && txt.exists());
        sum.summarized += usize::from(job.summary && md.exists());
        match res {
            Ok(title) => {
                if let Some(title) = &title {
                    let _ = db.set_title_ai(&job.audio, Some(title));
                }
                let _ = db.set_error(&job.audio, None);
                emit(Event::Info(format!("{what} 완료: {name}")));
                if job.summary {
                    emit(Event::Summarized(&job.audio));
                }
            }
            Err(e) => {
                sum.failed += 1;
                let _ = db.set_error(&job.audio, Some(&format!("{e:#}")));
                emit(Event::Error(format!("{what} 실패: {name} :: {e:#}")));
            }
        }
        emit(Event::Working(None));
    }
    if t.has_leftover() {
        emit(Event::Error("NotebookLM에 올린 파일 일부를 지우지 못했습니다. 다음 처리 때 다시 지웁니다.".into()));
    }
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

    /// The whole engine against a real connector (a local folder): first run copies, second
    /// run skips, a changed file comes again, and a locally deleted one obeys the rule.
    #[tokio::test]
    async fn syncs_a_local_folder_end_to_end() {
        use crate::connectors::local::LocalFolder;
        let base = std::env::temp_dir().join(format!("omni-sync-engine-{}", std::process::id()));
        let (src, dst) = (base.join("src"), base.join("dst"));
        std::fs::create_dir_all(src.join("회의")).unwrap();
        std::fs::write(src.join("a.m4a"), "one").unwrap();
        std::fs::write(src.join("회의/b.m4a"), "two").unwrap();
        std::fs::write(src.join("skip.pdf"), "x").unwrap();
        let db = Db::open(&base.join("test.db")).unwrap();
        let mut rule = SyncRule { folder_id: src.to_string_lossy().into_owned(), local_path: dst.to_string_lossy().into_owned(), ..Default::default() };
        rule.filter.extensions = vec!["m4a".into()];
        rule.id = db.save_rule(&rule).unwrap();
        let run = |rule: SyncRule| {
            let db = &db;
            async move { super::run(db, &LocalFolder, &rule, "", &|_| {}).await.unwrap() }
        };

        let first = run(rule.clone()).await;
        assert_eq!((first.downloaded, first.skipped, first.failed), (2, 0, 0));
        assert_eq!(std::fs::read_to_string(dst.join("회의/b.m4a")).unwrap(), "two");
        assert!(!dst.join("skip.pdf").exists());
        assert!(db.item_for(&dst.join("a.m4a")).unwrap().is_some());

        // A download cut short by quitting leaves a partial file; the next run clears it.
        let partial = dst.join("회의/.c.m4a.omnisync-part");
        std::fs::write(&partial, "half").unwrap();
        let second = run(rule.clone()).await;
        assert_eq!((second.downloaded, second.skipped), (0, 2));
        assert!(!partial.exists());

        // Deleted locally: comes back by default, stays away when the rule says so.
        std::fs::remove_file(dst.join("a.m4a")).unwrap();
        assert_eq!(run(SyncRule { keep_deleted: true, ..rule.clone() }).await.downloaded, 0);
        assert!(!dst.join("a.m4a").exists());
        assert_eq!(run(rule.clone()).await.downloaded, 1);
        assert!(dst.join("a.m4a").exists());

        // A source file that changed is fetched again (modification time moves on).
        std::thread::sleep(std::time::Duration::from_millis(1100));
        std::fs::write(src.join("회의/b.m4a"), "two, edited").unwrap();
        assert_eq!(run(rule.clone()).await.downloaded, 1);
        assert_eq!(std::fs::read_to_string(dst.join("회의/b.m4a")).unwrap(), "two, edited");
        std::fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn idempotency() {
        let dir = std::env::temp_dir().join(format!("omni-sync-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let dest = dir.join("a.mp3");
        std::fs::write(&dest, b"x").unwrap();
        let f = file("a", "a.mp3", "");
        let rec = |md5: &str, t: &str, p: &Path| Download { md5: Some(md5.into()), modified_time: t.into(), local_path: p.to_string_lossy().into_owned() };

        assert!(needs_download(None, &f, &dest, false));
        assert!(!needs_download(Some(&rec("m1", "t1", &dest)), &f, &dest, false));
        assert!(needs_download(Some(&rec("m2", "t1", &dest)), &f, &dest, false)); // content changed
        assert!(needs_download(Some(&rec("m1", "t2", &dest)), &f, &dest, false)); // modified
        assert!(needs_download(Some(&rec("m1", "t1", &dir.join("old.mp3"))), &f, &dest, false)); // target moved
        std::fs::remove_file(&dest).unwrap();
        assert!(needs_download(Some(&rec("m1", "t1", &dest)), &f, &dest, false)); // local copy deleted
        assert!(!needs_download(Some(&rec("m1", "t1", &dest)), &f, &dest, true)); // ...and meant to stay deleted
        assert!(needs_download(Some(&rec("m2", "t1", &dest)), &f, &dest, true)); // but a new version still comes
        assert!(needs_download(None, &f, &dest, true));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
