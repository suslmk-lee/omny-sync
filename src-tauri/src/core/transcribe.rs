//! Audio transcription through NotebookLM, driven by the unofficial `notebooklm` CLI
//! (https://github.com/teng-lin/notebooklm-py): upload the file as a source, read back the
//! text NotebookLM indexed for it, then delete the source again.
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

    /// Transcribe `audio` into `dest`. The uploaded source is removed whether or not it worked.
    pub async fn transcribe(&self, audio: &Path, dest: &Path) -> Result<()> {
        let nb = self.notebook.as_str();
        let audio = audio.to_str().context("경로가 UTF-8이 아닙니다")?;
        let added = run(&self.cli, &["source", "add", audio, "--type", "file", "-n", nb, "--json"], Duration::from_secs(900)).await?;
        let source = json_str(&added, "/source/id")?;

        let tmp = PathBuf::from(format!("{}.part", dest.display()));
        let res: Result<()> = async {
            // Long recordings take a while to index.
            run(&self.cli, &["source", "wait", &source, "-n", nb, "--timeout", "1800", "--json"], Duration::from_secs(1860)).await?;
            let tmp_str = tmp.to_str().context("경로가 UTF-8이 아닙니다")?;
            run(&self.cli, &["source", "fulltext", &source, "-n", nb, "-o", tmp_str, "--force"], SHORT).await?;
            tokio::fs::rename(&tmp, dest).await?;
            Ok(())
        }
        .await;
        let _ = tokio::fs::remove_file(&tmp).await;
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
    }

    /// Talks to the real NotebookLM account:
    /// `OMNISYNC_TEST_AUDIO=/path/to.m4a cargo test real_transcription -- --ignored --nocapture`
    #[tokio::test]
    #[ignore]
    async fn real_transcription() {
        let audio = PathBuf::from(std::env::var("OMNISYNC_TEST_AUDIO").expect("set OMNISYNC_TEST_AUDIO"));
        let dest = std::env::temp_dir().join(format!("omni-sync-transcript-{}.txt", std::process::id()));
        Transcriber::connect().await.unwrap().transcribe(&audio, &dest).await.unwrap();
        let text = std::fs::read_to_string(&dest).unwrap();
        std::fs::remove_file(&dest).unwrap();
        println!("{} chars", text.chars().count());
        assert!(!text.trim().is_empty());
    }
}
