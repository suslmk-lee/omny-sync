import { useEffect, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { Alert, Copy, Dot, small } from "./bits";
import { btn, btnGhost, card, input } from "./ui";

type Engine = { installed: boolean; signed_in: boolean; account: string | null; problem: string | null };
type Settings = { summary_prompt: string; default_prompt: string };

const INSTALL = 'uv tool install "notebooklm-py[browser]"';
const LOGIN = "notebooklm login";

function Command({ text }: { text: string }) {
  return (
    <div className="flex items-center gap-2">
      <code className="min-w-0 flex-1 truncate rounded bg-slate-900 px-3 py-1.5 font-mono text-xs text-slate-200">{text}</code>
      <Copy text={text} className={small} />
    </div>
  );
}

/** How recordings are turned into transcripts, titles and summaries. */
export default function Processing() {
  const [engine, setEngine] = useState<Engine | null>(null); // null = checking
  const [settings, setSettings] = useState<Settings | null>(null);
  const [prompt, setPrompt] = useState("");
  const [error, setError] = useState("");

  const check = () => {
    setEngine(null);
    invoke<Engine>("check_engine").then(setEngine);
  };
  const apply = (s: Settings) => (setSettings(s), setPrompt(s.summary_prompt), setError(""));
  useEffect(() => {
    check();
    invoke<Settings>("get_processing").then(apply, (e) => setError(String(e)));
  }, []);
  const save = (value: string) => invoke<Settings>("set_summary_prompt", { prompt: value }).then(apply, (e) => setError(String(e)));

  const ready = engine?.installed && engine.signed_in;
  return (
    <>
      <section className={card}>
        <div className="flex items-start justify-between gap-4">
          <div>
            <h2 className="text-sm font-semibold">전사 엔진 :: Google NotebookLM</h2>
            <p className="mt-1 text-xs text-slate-500">
              녹음을 내 Google 계정의 NotebookLM에 올려 전사 · 제목 · 요약을 받고, 올린 파일은 바로 지웁니다. 비공식 도구(notebooklm CLI)를 거치므로 Google 쪽 변경으로 멈출 수 있습니다.
            </p>
          </div>
          <button className={btnGhost} disabled={!engine} onClick={check}>다시 확인</button>
        </div>
        <p className="mt-3 flex items-center gap-2 text-sm">
          <Dot state={!engine ? "off" : ready ? "ok" : "bad"} />
          {!engine ? "상태 확인 중…" : ready ? `사용할 수 있습니다${engine.account ? ` :: ${engine.account}` : ""}` : engine.problem}
        </p>
        {engine && !ready && (
          <div className="mt-3 space-y-2 rounded-md bg-slate-50 p-3">
            <p className="text-xs text-slate-600">{engine.installed ? "터미널에서 다시 로그인하세요." : "터미널에서 아래 두 명령을 차례로 실행하세요."}</p>
            {!engine.installed && <Command text={INSTALL} />}
            <Command text={LOGIN} />
          </div>
        )}
      </section>

      <section className={card}>
        <h2 className="text-sm font-semibold">요약 지시문</h2>
        <p className="mt-1 mb-3 text-xs text-slate-500">
          요약을 만들 때 NotebookLM에 그대로 전달됩니다. 모든 규칙에 적용되며, 이미 만든 요약은 바뀌지 않습니다 (보관함의 '요약 다시 만들기'로 새로 만들 수 있습니다).
        </p>
        <textarea className={input + " !h-28 resize-y"} value={prompt} onChange={(e) => setPrompt(e.target.value)} />
        <Alert>{error}</Alert>
        <div className="mt-3 flex justify-end gap-2">
          {settings && settings.summary_prompt !== settings.default_prompt && (
            <button className={btnGhost} onClick={() => save("")}>기본값으로</button>
          )}
          <button className={btn} disabled={!settings || prompt.trim() === settings.summary_prompt} onClick={() => save(prompt)}>저장</button>
        </div>
      </section>

      <section className={card}>
        <h2 className="text-sm font-semibold">어떤 녹음을 처리하나요</h2>
        <ul className="mt-2 list-disc space-y-1 pl-5 text-sm text-slate-600">
          <li>'소스'의 규칙마다 <b>음성 자동 전사</b>와 <b>요약 생성</b>을 켜고 끕니다.</li>
          <li>결과는 음성 옆에 <code>파일명.m4a.txt</code>, <code>파일명.m4a.summary.md</code>로 저장됩니다.</li>
          <li>실패한 녹음은 30분 뒤부터 간격을 늘려 가며 다시 시도하고, 보관함에서 바로 다시 시도할 수도 있습니다.</li>
        </ul>
      </section>
    </>
  );
}
