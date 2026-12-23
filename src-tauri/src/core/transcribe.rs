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

/// The transcript sits next to the audio: `memo.m4a` → `memo.txt`.
/// Two recordings that differ only by extension would share one transcript.
pub fn transcript_path(audio: &Path) -> PathBuf {
    audio.with_extension("txt")
}

/// `memo.m4a` → `memo.summary.md`.
pub fn summary_path(audio: &Path) -> PathBuf {
    audio.with_extension("summary.md")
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
        let msg = format!("{}{}", String::from_utf8_lossy(&out.stderr), String::from_utf8_lossy(&out.stdout));
        bail!("notebooklm {}: {}", args[0], msg.trim().chars().take(300).collect::<String>());
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

fn json_str(json: &str, pointer: &str) -> Result<String> {
    let v: Value = serde_json::from_str(json).context("notebooklm 출력 해석 실패")?;
    v.pointer(pointer).and_then(Value::as_str).map(str::to_owned).with_context(|| format!("notebooklm 출력에 {pointer} 없음"))
}

const SHORT: Duration = Duration::from_secs(120);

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
        Ok(Self { cli, notebook })
    }

    /// Upload `file` (a recording, or an existing transcript when only the summary is
    /// missing) and save what was asked for. Each result is saved as soon as it exists, so
    /// a failed summary still leaves the transcript. The upload is removed either way.
    pub async fn process(&self, file: &Path, transcript: Option<&Path>, summary: Option<(&Path, &str)>) -> Result<()> {
        let nb = self.notebook.as_str();
        // The CLI refuses paths that pass through a symlink (/tmp, some cloud folders).
        let file = tokio::fs::canonicalize(file).await?;
        let file = file.to_str().context("경로가 UTF-8이 아닙니다")?;
        let added = run(&self.cli, &["source", "add", file, "--type", "file", "-n", nb, "--json"], Duration::from_secs(900)).await?;
        let source = json_str(&added, "/source/id")?;

        let res: Result<()> = async {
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
            if let Some((dest, prompt)) = summary {
                // `--new`: this notebook is scratch space, so never continue an old conversation.
                let asked = run(&self.cli, &["ask", "-n", nb, "-s", &source, "--new", "--json", "--", prompt], Duration::from_secs(600)).await?;
                let answer = strip_citations(json_str(&asked, "/answer")?.trim());
                if answer.is_empty() {
                    bail!("NotebookLM이 빈 요약을 돌려주었습니다");
                }
                write_atomic(dest, &format!("{answer}\n")).await?;
            }
            Ok(())
        }
        .await;
        if let Err(e) = run(&self.cli, &["source", "delete", &source, "-n", nb, "-y", "--json"], SHORT).await {
            tracing::warn!("NotebookLM 소스 삭제 실패 ({source}): {e:#}");
        }
        res
    }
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
        assert_eq!(transcript_path(Path::new("a/음성 1.m4a")), Path::new("a/음성 1.txt"));
        assert_eq!(summary_path(Path::new("a/음성 1.m4a")), Path::new("a/음성 1.summary.md"));
    }

    #[test]
    fn citations_are_removed_but_other_brackets_stay() {
        assert_eq!(strip_citations("요약입니다 [1, 2]. 다음 [3]"), "요약입니다. 다음");
        assert_eq!(strip_citations("범위 [1-3] 그리고 [12]끝"), "범위 그리고끝");
        assert_eq!(strip_citations("[할 일] 목록 [a1] [] [ ]"), "[할 일] 목록 [a1] [] [ ]");
        assert_eq!(strip_citations("닫히지 않은 [1"), "닫히지 않은 [1");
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
        t.process(&audio, Some(&txt), Some((&md, prompt))).await.unwrap();
        t.process(&txt, None, Some((&md2, prompt))).await.unwrap(); // summary from an existing transcript
        for f in [&txt, &md, &md2] {
            let text = std::fs::read_to_string(f).unwrap();
            println!("{}: {} chars", f.file_name().unwrap().to_string_lossy(), text.chars().count());
            assert!(!text.trim().is_empty());
        }
        assert!(!std::fs::read_to_string(&md).unwrap().contains("[1"));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
