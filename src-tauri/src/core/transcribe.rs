//! Audio transcription and summaries through NotebookLM, driven by the unofficial
//! `notebooklm` CLI (https://github.com/teng-lin/notebooklm-py): upload the file as a source,
//! read back the text NotebookLM indexed for it, optionally ask for a summary, then delete
//! the source again.
//!
//! The CLI talks to undocumented endpoints with the user's browser session, so every
//! failure here is expected to happen some day and must never fail the sync itself.

use std::{
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};

use anyhow::{bail, Context, Result};
use serde_json::Value;
use tokio::process::Command;

const NOTEBOOK_TITLE: &str = "OmniSync 전사";
const AUDIO_EXTENSIONS: &[&str] = &["m4a", "mp3", "wav", "aac", "flac", "ogg", "opus", "wma", "amr", "aiff", "3gp"];

pub fn is_audio(path: &Path) -> bool {
    path.extension().and_then(|e| e.to_str()).is_some_and(|e| AUDIO_EXTENSIONS.contains(&e.to_lowercase().as_str()))
}

fn with_suffix(audio: &Path, suffix: &str) -> PathBuf {
    let mut name = audio.as_os_str().to_owned();
    name.push(suffix);
    name.into()
}

/// The transcript sits next to the audio under its full name: `memo.m4a` → `memo.m4a.txt`.
/// Keeping the audio extension means `memo.mp3` gets its own, and a real `memo.txt` that
/// came from the cloud is never mistaken for one.
pub fn transcript_path(audio: &Path) -> PathBuf {
    with_suffix(audio, ".txt")
}

/// `memo.m4a` → `memo.m4a.summary.md`.
pub fn summary_path(audio: &Path) -> PathBuf {
    with_suffix(audio, ".summary.md")
}

/// Where versions up to 0.1.7 kept these files: (`memo.txt`, `memo.summary.md`).
pub fn legacy_paths(audio: &Path) -> (PathBuf, PathBuf) {
    (audio.with_extension("txt"), audio.with_extension("summary.md"))
}

/// NotebookLM answers carry citation markers like ` [1]` or `[1, 2]`; they point at
/// passages inside the notebook and mean nothing in a saved file.
fn strip_citations(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(open) = rest.find('[') {
        let (before, tail) = rest.split_at(open);
        let close = tail.find(']').filter(|&c| {
            let inner = &tail[1..c];
            inner.chars().any(|ch| ch.is_ascii_digit()) && inner.chars().all(|ch| ch.is_ascii_digit() || ", -–".contains(ch))
        });
        match close {
            Some(c) => {
                out.push_str(before.strip_suffix(' ').unwrap_or(before));
                rest = &tail[c + 1..];
            }
            None => {
                out.push_str(before);
                out.push('[');
                rest = &tail[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

const TITLE_RULE: &str = "첫 줄에는 이 녹음의 제목만 적어 주세요. 형식은 '제목: ' 뒤에 30자 이내 한국어 명사구이고, 따옴표나 출처 표시는 붙이지 않습니다.";

fn clean_title(raw: &str) -> Option<String> {
    let t: String = raw.trim().trim_matches(|c: char| c.is_whitespace() || "\"'“”‘’*#`".contains(c)).chars().take(80).collect();
    (!t.is_empty()).then_some(t)
}

/// Split an answer that was asked to start with a `제목: …` line into the title and the rest.
/// Without that line there is no title and the whole answer is the rest.
fn split_title(answer: &str) -> (Option<String>, &str) {
    let answer = answer.trim_start();
    let (first, rest) = answer.split_once('\n').unwrap_or((answer, ""));
    let line = first.trim().trim_start_matches(['#', '*', ' ']);
    match line.strip_prefix("제목") {
        Some(t) if t.trim_start().starts_with([':', '：']) => (clean_title(t.trim_start().trim_start_matches([':', '：'])), rest.trim_start()),
        _ => (None, answer),
    }
}

/// Write through a temp file so a half-written result never sits under the real name.
async fn write_atomic(dest: &Path, text: &str) -> Result<()> {
    let tmp = PathBuf::from(format!("{}.part", dest.display()));
    tokio::fs::write(&tmp, text).await?;
    tokio::fs::rename(&tmp, dest).await?;
    Ok(())
}

pub struct Transcriber {
    cli: PathBuf,
    notebook: String,
    /// Set when an upload could not be deleted; `connect` sweeps such leftovers next time.
    leftover: std::sync::atomic::AtomicBool,
}

/// Apps launched from Finder don't inherit the shell's PATH, so look where `uv tool` and
/// `pipx` install as well.
fn find_cli() -> Option<PathBuf> {
    let home = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_default();
    let name = if cfg!(windows) { "notebooklm.exe" } else { "notebooklm" };
    std::env::var_os("PATH")
        .map(|p| std::env::split_paths(&p).collect::<Vec<_>>())
        .unwrap_or_default()
        .into_iter()
        .chain([home.join(".local/bin"), "/opt/homebrew/bin".into(), "/usr/local/bin".into()])
        .map(|dir| dir.join(name))
        .find(|p| p.is_file())
}

/// Run the CLI and return stdout; on failure the error carries what the CLI printed.
async fn run(cli: &Path, args: &[&str], timeout: Duration) -> Result<String> {
    let child = Command::new(cli).args(args).stdin(Stdio::null()).kill_on_drop(true).output();
    let out = tokio::time::timeout(timeout, child).await.context("notebooklm 응답 시간 초과")??;
    if !out.status.success() {
        let (stdout, stderr) = (String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
        // With --json the reason is a field of the answer; otherwise it is the last line
        // printed (above it is the tool's own trace).
        let json: Value = serde_json::from_str(&stdout).unwrap_or_default();
        let field = ["/error/message", "/error", "/message", "/detail"].iter().find_map(|p| json.pointer(p)?.as_str());
        let last_line = |text: &'_ str| text.lines().rev().map(str::trim).find(|l| !l.is_empty()).map(str::to_owned);
        let last = field.map(str::to_owned).or_else(|| last_line(&stderr)).or_else(|| last_line(&stdout)).unwrap_or_else(|| "이유를 알리지 않고 실패했습니다".into());
        bail!("NotebookLM 도구 오류 ({}): {}", args[0], last.chars().take(200).collect::<String>());
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

fn json_str(json: &str, pointer: &str) -> Result<String> {
    let v: Value = serde_json::from_str(json).context("notebooklm 출력 해석 실패")?;
    v.pointer(pointer).and_then(Value::as_str).map(str::to_owned).with_context(|| format!("notebooklm 출력에 {pointer} 없음"))
}

const SHORT: Duration = Duration::from_secs(120);

/// Whether transcription can run right now, in terms the UI can show.
#[derive(serde::Serialize)]
pub struct EngineStatus {
    /// The CLI is installed.
    pub installed: bool,
    /// Signed in and the session works.
    pub signed_in: bool,
    pub account: Option<String>,
    /// What is wrong, if anything.
    pub problem: Option<String>,
}

pub async fn diagnose() -> EngineStatus {
    let Some(cli) = find_cli() else {
        return EngineStatus { installed: false, signed_in: false, account: None, problem: Some("notebooklm CLI가 설치되어 있지 않습니다".into()) };
    };
    // The CLI reports a failed check in its JSON, with a non-zero exit code or without.
    let out = Command::new(&cli).args(["auth", "check", "--test", "--json"]).stdin(Stdio::null()).kill_on_drop(true).output();
    let json: Option<Value> = match tokio::time::timeout(SHORT, out).await {
        Ok(Ok(out)) => serde_json::from_slice(&out.stdout).ok(),
        _ => None,
    };
    match json {
        Some(v) => {
            let signed_in = v["status"] == "ok";
            let problem = (!signed_in).then(|| "NotebookLM 로그인이 만료되었거나 없습니다. 터미널에서 notebooklm login 을 실행해 주세요.".to_owned());
            EngineStatus { installed: true, signed_in, account: v["account"]["email"].as_str().map(str::to_owned), problem }
        }
        None => EngineStatus { installed: true, signed_in: false, account: None, problem: Some("notebooklm CLI가 응답하지 않습니다".into()) },
    }
}

impl Transcriber {
    /// Locate the CLI and the notebook used as a scratch space (created on first use).
    pub async fn connect() -> Result<Self> {
        let cli = find_cli().context("notebooklm CLI를 찾을 수 없습니다 (설치: uv tool install \"notebooklm-py[browser]\" 후 notebooklm login)")?;
        let list: Value = serde_json::from_str(&run(&cli, &["list", "--json"], SHORT).await?).context("notebooklm 출력 해석 실패")?;
        let existing = list["notebooks"].as_array().into_iter().flatten().find(|n| n["title"] == NOTEBOOK_TITLE).and_then(|n| n["id"].as_str());
        let notebook = match existing {
            Some(id) => id.to_owned(),
            None => json_str(&run(&cli, &["create", NOTEBOOK_TITLE, "--json"], SHORT).await?, "/notebook/id")?,
        };
        let me = Self { cli, notebook, leftover: Default::default() };
        me.sweep().await;
        Ok(me)
    }

    /// Delete everything in the scratch notebook. Nothing is supposed to stay there, so
    /// whatever is found is an upload an earlier run failed to remove.
    async fn sweep(&self) {
        let nb = self.notebook.as_str();
        let Ok(listed) = run(&self.cli, &["source", "list", "-n", nb, "--json"], SHORT).await else { return };
        let Ok(listed) = serde_json::from_str::<Value>(&listed) else { return };
        for id in listed["sources"].as_array().into_iter().flatten().filter_map(|s| s["id"].as_str()) {
            match run(&self.cli, &["source", "delete", id, "-n", nb, "-y", "--json"], SHORT).await {
                Ok(_) => tracing::info!("NotebookLM에 남아 있던 업로드 삭제: {id}"),
                Err(e) => tracing::warn!("NotebookLM 잔여 업로드 삭제 실패 ({id}): {e:#}"),
            }
        }
    }

    /// True if some upload is known to be still sitting in NotebookLM.
    pub fn has_leftover(&self) -> bool {
        self.leftover.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Upload `file` (a recording, or an existing transcript when that is all that is needed)
    /// and produce what was asked for: transcript and summary go to the given paths, the
    /// title is returned. Each result is saved as soon as it exists, so a failed summary
    /// still leaves the transcript. The upload is removed either way.
    pub async fn process(&self, file: &Path, transcript: Option<&Path>, summary: Option<(&Path, &str)>, title: bool) -> Result<Option<String>> {
        let nb = self.notebook.as_str();
        // The CLI refuses paths that pass through a symlink (/tmp, some cloud folders).
        let file = tokio::fs::canonicalize(file).await?;
        let file = file.to_str().context("경로가 UTF-8이 아닙니다")?;
        let added = run(&self.cli, &["source", "add", file, "--type", "file", "-n", nb, "--json"], Duration::from_secs(900)).await?;
        let source = json_str(&added, "/source/id")?;
        // `--new`: this notebook is scratch space, so never continue an old conversation.
        let ask = |prompt: String| {
            let source = source.clone();
            async move {
                let asked = run(&self.cli, &["ask", "-n", nb, "-s", &source, "--new", "--json", "--", &prompt], Duration::from_secs(600)).await?;
                Ok::<_, anyhow::Error>(strip_citations(json_str(&asked, "/answer")?.trim()))
            }
        };

        let res: Result<Option<String>> = async {
            // Long recordings take a while to index.
            run(&self.cli, &["source", "wait", &source, "-n", nb, "--timeout", "1800", "--json"], Duration::from_secs(1860)).await?;
            if let Some(dest) = transcript {
                let tmp = format!("{}.part", dest.display());
                let fetched = run(&self.cli, &["source", "fulltext", &source, "-n", nb, "-o", &tmp, "--force"], SHORT).await;
                if fetched.is_err() {
                    let _ = tokio::fs::remove_file(&tmp).await;
                }
                fetched?;
                tokio::fs::rename(&tmp, dest).await?;
            }
            match summary {
                // One question for both when both are wanted: it costs the same as the summary alone.
                Some((dest, prompt)) => {
                    let answer = ask(if title { format!("{TITLE_RULE} 둘째 줄부터는 다음 지시를 따르세요.\n{prompt}") } else { prompt.to_owned() }).await?;
                    let (found, body) = if title { split_title(&answer) } else { (None, answer.as_str()) };
                    if body.trim().is_empty() {
                        bail!("NotebookLM이 빈 요약을 돌려주었습니다");
                    }
                    write_atomic(dest, &format!("{}\n", body.trim_end())).await?;
                    Ok(found)
                }
                None if title => {
                    let answer = ask(format!("{TITLE_RULE} 다른 내용은 적지 마세요.")).await?;
                    // Asked for nothing but the title: accept a bare one-liner too.
                    Ok(split_title(&answer).0.or_else(|| clean_title(answer.lines().next().unwrap_or_default())))
                }
                None => Ok(None),
            }
        }
        .await;
        let delete = ["source", "delete", &source, "-n", nb, "-y", "--json"];
        if run(&self.cli, &delete, SHORT).await.is_err() {
            tokio::time::sleep(Duration::from_secs(3)).await;
            if let Err(e) = run(&self.cli, &delete, SHORT).await {
                tracing::warn!("NotebookLM 소스 삭제 실패 ({source}): {e:#}");
                self.leftover.store(true, std::sync::atomic::Ordering::Relaxed);
            }
        }
        res
    }
}

// ---- Follow-up questions ---------------------------------------------------------------
//
// A conversation needs its source to stay in NotebookLM, and a notebook holds exactly one
// conversation. So each recording the user asks about gets a notebook of its own, holding
// its transcript, which stays until the user deletes it. The scratch notebook above is
// still emptied after every job.

const CHAT_TITLE: &str = "OmniSync 질문";

/// Start a conversation: a new notebook with the recording's transcript in it. Returns the notebook's id.
pub async fn chat_open(title: &str, transcript: &Path) -> Result<String> {
    let cli = find_cli().context("notebooklm CLI를 찾을 수 없습니다. '처리' 메뉴에서 전사 엔진을 확인해 주세요")?;
    let notebook = json_str(&run(&cli, &["create", &format!("{CHAT_TITLE} :: {title}"), "--json"], SHORT).await?, "/notebook/id")?;
    let res: Result<()> = async {
        let file = tokio::fs::canonicalize(transcript).await?;
        let added = run(&cli, &["source", "add", file.to_str().context("경로가 UTF-8이 아닙니다")?, "--type", "file", "-n", &notebook, "--json"], Duration::from_secs(300)).await?;
        run(&cli, &["source", "wait", &json_str(&added, "/source/id")?, "-n", &notebook, "--timeout", "300", "--json"], Duration::from_secs(360)).await?;
        Ok(())
    }
    .await;
    if let Err(e) = res {
        // Don't leave a half-made notebook behind.
        let _ = run(&cli, &["delete", "-n", &notebook, "-y", "--json"], SHORT).await;
        return Err(e);
    }
    Ok(notebook)
}

/// Ask the next question in a recording's conversation.
pub async fn chat_ask(notebook: &str, question: &str) -> Result<String> {
    let cli = find_cli().context("notebooklm CLI를 찾을 수 없습니다")?;
    let asked = run(&cli, &["ask", "-n", notebook, "--json", "--", question], Duration::from_secs(600)).await?;
    Ok(strip_citations(json_str(&asked, "/answer")?.trim()))
}

/// Delete a conversation's notebook, transcript and all. Succeeds if it is already gone.
pub async fn chat_close(notebook: &str) -> Result<()> {
    let cli = find_cli().context("notebooklm CLI를 찾을 수 없습니다")?;
    let Err(e) = run(&cli, &["delete", "-n", notebook, "-y", "--json"], SHORT).await else { return Ok(()) };
    // Deleted on the NotebookLM site meanwhile? Then there is nothing left to delete.
    let list: Value = serde_json::from_str(&run(&cli, &["list", "--json"], SHORT).await?).context("notebooklm 출력 해석 실패")?;
    if list["notebooks"].as_array().is_some_and(|all| !all.iter().any(|n| n["id"] == notebook)) {
        return Ok(());
    }
    Err(e)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn audio_detection_and_transcript_path() {
        assert!(is_audio(Path::new("a/음성 1.M4A")));
        assert!(is_audio(Path::new("x.mp3")));
        assert!(!is_audio(Path::new("x.txt")));
        assert!(!is_audio(Path::new("m4a")));
        assert_eq!(transcript_path(Path::new("a/음성 1.m4a")), Path::new("a/음성 1.m4a.txt"));
        assert_eq!(summary_path(Path::new("a/음성 1.m4a")), Path::new("a/음성 1.m4a.summary.md"));
        assert_ne!(transcript_path(Path::new("memo.mp3")), transcript_path(Path::new("memo.m4a")));
        assert_eq!(legacy_paths(Path::new("a/음성 1.m4a")), (PathBuf::from("a/음성 1.txt"), PathBuf::from("a/음성 1.summary.md")));
    }

    #[test]
    fn citations_are_removed_but_other_brackets_stay() {
        assert_eq!(strip_citations("요약입니다 [1, 2]. 다음 [3]"), "요약입니다. 다음");
        assert_eq!(strip_citations("범위 [1-3] 그리고 [12]끝"), "범위 그리고끝");
        assert_eq!(strip_citations("[할 일] 목록 [a1] [] [ ]"), "[할 일] 목록 [a1] [] [ ]");
        assert_eq!(strip_citations("닫히지 않은 [1"), "닫히지 않은 [1");
    }

    #[test]
    fn title_line_is_split_off() {
        assert_eq!(split_title("제목: 주간 회의 정리\n\n**한 줄 요약**\n내용"), (Some("주간 회의 정리".into()), "**한 줄 요약**\n내용"));
        assert_eq!(split_title("**제목: \"출시 일정\"**\n본문"), (Some("출시 일정".into()), "본문"));
        assert_eq!(split_title("제목 : 한 줄만"), (Some("한 줄만".into()), ""));
        assert_eq!(split_title("**한 줄 요약**\n제목 없음"), (None, "**한 줄 요약**\n제목 없음"));
        assert_eq!(split_title("제목없는 문장입니다\n본문").0, None);
        assert_eq!(clean_title("  **  "), None);
    }

    /// Talks to the real NotebookLM account with a made-up transcript, and cleans up after itself:
    /// `cargo test real_chat -- --ignored --nocapture`
    #[tokio::test]
    #[ignore]
    async fn real_chat() {
        let file = std::env::temp_dir().join(format!("omni-sync-chat-{}.txt", std::process::id()));
        std::fs::write(&file, "화자 1: 이번 주 배포는 목요일 오후 세 시에 합니다.\n화자 2: 담당자는 김하늘 님이고, 점검은 수요일에 끝냅니다.\n").unwrap();
        let notebook = chat_open("시험", &file).await.unwrap();
        let first = chat_ask(&notebook, "배포는 언제 하나요?").await.unwrap();
        println!("1: {first}");
        assert!(first.contains("목요일"));
        // "그" only makes sense if the conversation continues.
        let second = chat_ask(&notebook, "그 담당자는 누구인가요? 이름만 답하세요.").await.unwrap();
        println!("2: {second}");
        assert!(second.contains("김하늘"));
        chat_close(&notebook).await.unwrap();
        chat_close(&notebook).await.unwrap(); // already gone: still fine
        assert!(chat_ask(&notebook, "아직 있나요?").await.is_err());
        std::fs::remove_file(&file).unwrap();
    }

    /// Talks to the real NotebookLM account:
    /// `OMNISYNC_TEST_AUDIO=/path/to.m4a cargo test real_transcription -- --ignored --nocapture`
    #[tokio::test]
    #[ignore]
    async fn real_transcription() {
        let audio = PathBuf::from(std::env::var("OMNISYNC_TEST_AUDIO").expect("set OMNISYNC_TEST_AUDIO"));
        let dir = std::env::temp_dir().join(format!("omni-sync-transcribe-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (txt, md, md2) = (dir.join("a.txt"), dir.join("a.summary.md"), dir.join("b.summary.md"));
        let t = Transcriber::connect().await.unwrap();
        let prompt = crate::models::DEFAULT_SUMMARY_PROMPT;
        let title = t.process(&audio, Some(&txt), Some((&md, prompt)), true).await.unwrap();
        println!("title: {title:?}");
        assert!(title.is_some());
        assert!(!std::fs::read_to_string(&md).unwrap().contains("제목:"));
        t.process(&txt, None, Some((&md2, prompt)), false).await.unwrap(); // summary from an existing transcript
        let only_title = t.process(&txt, None, None, true).await.unwrap();
        println!("title only: {only_title:?}");
        assert!(only_title.is_some());
        for f in [&txt, &md, &md2] {
            let text = std::fs::read_to_string(f).unwrap();
            println!("{}: {} chars", f.file_name().unwrap().to_string_lossy(), text.chars().count());
            assert!(!text.trim().is_empty());
        }
        assert!(!std::fs::read_to_string(&md).unwrap().contains("[1"));
        std::fs::remove_dir_all(&dir).unwrap();
        assert!(!t.has_leftover());
    }

    /// An upload left behind by a failed run is removed the next time we connect.
    /// `cargo test real_leftover_sweep -- --ignored`
    #[tokio::test]
    #[ignore]
    async fn real_leftover_sweep() {
        let t = Transcriber::connect().await.unwrap();
        let note = std::env::temp_dir().canonicalize().unwrap().join(format!("omni-sync-leftover-{}.txt", std::process::id()));
        std::fs::write(&note, "남겨진 업로드").unwrap();
        let nb = t.notebook.as_str();
        run(&t.cli, &["source", "add", note.to_str().unwrap(), "--type", "file", "-n", nb, "--json"], SHORT).await.unwrap();
        std::fs::remove_file(&note).unwrap();
        let count = |json: String| serde_json::from_str::<Value>(&json).unwrap()["sources"].as_array().unwrap().len();
        assert_eq!(count(run(&t.cli, &["source", "list", "-n", nb, "--json"], SHORT).await.unwrap()), 1);
        Transcriber::connect().await.unwrap();
        assert_eq!(count(run(&t.cli, &["source", "list", "-n", nb, "--json"], SHORT).await.unwrap()), 0);
    }
}
