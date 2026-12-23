import { useEffect, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { btnGhost, card, input } from "./ui";

type LocalFile = { path: string; name: string; size: number; modified: number; audio: boolean; transcript: boolean; summary: boolean };
type View = "transcript" | "summary";

const size = (b: number) => (b >= 1048576 ? `${(b / 1048576).toFixed(1)} MB` : `${Math.max(1, Math.round(b / 1024))} KB`);
const when = (secs: number) => new Date(secs * 1000).toLocaleString([], { dateStyle: "short", timeStyle: "short" });
const isText = (f: LocalFile) => /\.(txt|md)$/i.test(f.name);

/** Just enough Markdown for NotebookLM's answers: headings, bullets, and bold. */
function Markdown({ text }: { text: string }) {
  const inline = (s: string) =>
    s.split(/(\*\*[^*]+\*\*)/).map((part, i) => (part.startsWith("**") ? <strong key={i}>{part.slice(2, -2)}</strong> : part));
  return (
    <div className="space-y-1.5">
      {text.split("\n").map((line, i) => {
        const heading = line.match(/^#{1,6}\s+(.*)/);
        const bullet = line.match(/^(\s*)[*-]\s+(.*)/);
        if (heading) return <p key={i} className="pt-2 font-semibold">{inline(heading[1])}</p>;
        if (bullet)
          return (
            <p key={i} className="flex gap-2" style={{ paddingLeft: bullet[1].length * 8 }}>
              <span className="text-slate-400">•</span>
              <span>{inline(bullet[2])}</span>
            </p>
          );
        return line.trim() ? <p key={i}>{inline(line)}</p> : null;
      })}
    </div>
  );
}

function Badge({ on, children }: { on: boolean; children: React.ReactNode }) {
  return on ? <span className="rounded bg-blue-100 px-1.5 py-0.5 text-[10px] font-medium text-blue-700">{children}</span> : null;
}

/** Browser for the synced folder; `stamp` changes whenever the list should be re-read. */
export default function Files({ stamp }: { stamp: number }) {
  const [files, setFiles] = useState<LocalFile[] | null>(null);
  const [error, setError] = useState("");
  const [query, setQuery] = useState("");
  const [selected, setSelected] = useState<string | null>(null);
  const [view, setView] = useState<View>("transcript");
  const [text, setText] = useState<string | null>(null); // null = loading
  const [copied, setCopied] = useState(false);

  useEffect(() => {
    invoke<LocalFile[]>("list_local_files").then(
      (f) => (setFiles(f), setError("")),
      (e) => (setFiles([]), setError(String(e))),
    );
  }, [stamp]);

  const file = files?.find((f) => f.path === selected) ?? null;
  // What can be shown for this file, and under which reader kind.
  const kind = !file ? null : file.audio ? (view === "summary" ? file.summary && "summary" : file.transcript && "transcript") : isText(file) && "self";

  useEffect(() => {
    setCopied(false);
    if (!file || !kind) return setText("");
    let stale = false;
    setText(null);
    invoke<string>("read_local_text", { path: file.path, kind }).then(
      (t) => !stale && setText(t),
      (e) => !stale && setText(`불러오지 못했습니다: ${e}`),
    );
    return () => void (stale = true);
  }, [file?.path, kind, stamp]);

  const pick = (f: LocalFile) => {
    setSelected(f.path);
    // Open on the summary when there is one: that is what people want to read first.
    setView(f.summary ? "summary" : "transcript");
  };
  const copy = () => navigator.clipboard.writeText(text ?? "").then(() => setCopied(true));
  const shown = files?.filter((f) => f.path.toLowerCase().includes(query.trim().toLowerCase())) ?? [];
  const tab = (v: View, label: string, has: boolean) => (
    <button
      role="tab"
      aria-selected={view === v}
      className={`rounded px-3 py-1 text-sm ${view === v ? "bg-white font-medium shadow-sm" : "text-slate-600 hover:text-slate-900"} ${has ? "" : "opacity-50"}`}
      onClick={() => setView(v)}
    >
      {label}
    </button>
  );

  return (
    <div className="grid min-h-0 flex-1 grid-cols-[18rem_1fr] gap-3">
      <section className={card + " flex min-h-0 flex-col !p-0"}>
        <div className="border-b border-slate-200 p-2">
          <input className={input} type="search" placeholder="파일 이름 검색" value={query} onChange={(e) => setQuery(e.target.value)} />
        </div>
        <ul className="min-h-0 flex-1 overflow-y-auto">
          {shown.map((f) => (
            <li key={f.path}>
              <button
                className={`block w-full border-b border-slate-100 px-3 py-2 text-left hover:bg-slate-50 ${f.path === selected ? "bg-blue-50 hover:bg-blue-50" : ""}`}
                onClick={() => pick(f)}
              >
                <span className="block truncate text-sm" title={f.path}>{f.name}</span>
                <span className="mt-0.5 flex items-center gap-1.5 text-xs text-slate-500">
                  {when(f.modified)} · {size(f.size)}
                  <Badge on={f.transcript}>전사</Badge>
                  <Badge on={f.summary}>요약</Badge>
                </span>
              </button>
            </li>
          ))}
          {files && shown.length === 0 && (
            <li className="p-4 text-sm text-slate-500">{error || (query ? "검색 결과가 없습니다." : "동기화된 파일이 없습니다.")}</li>
          )}
          {!files && <li className="p-4 text-sm text-slate-500">불러오는 중…</li>}
        </ul>
        <p className="border-t border-slate-200 px-3 py-1.5 text-xs text-slate-500">{files ? `${shown.length}개` : ""}</p>
      </section>

      <section className={card + " flex min-h-0 flex-col"}>
        {!file ? (
          <p className="m-auto text-sm text-slate-500">왼쪽에서 파일을 선택하세요.</p>
        ) : (
          <>
            <div className="mb-3 flex items-start justify-between gap-3">
              <div className="min-w-0">
                <h2 className="truncate text-sm font-semibold" title={file.path}>{file.name}</h2>
                <p className="text-xs text-slate-500">{file.path.includes("/") ? `${file.path.slice(0, file.path.lastIndexOf("/"))} · ` : ""}{when(file.modified)} · {size(file.size)}</p>
              </div>
              <div className="flex gap-2">
                {kind && text && <button className={btnGhost} onClick={copy}>{copied ? "복사됨" : "복사"}</button>}
                <button className={btnGhost} onClick={() => invoke("reveal_local_file", { path: file.path })}>Finder에서 보기</button>
              </div>
            </div>
            {file.audio && (
              <div role="tablist" className="mb-3 flex w-fit gap-1 rounded-md bg-slate-100 p-1">
                {tab("summary", "요약", file.summary)}
                {tab("transcript", "전사", file.transcript)}
              </div>
            )}
            <div className="min-h-0 flex-1 overflow-y-auto rounded bg-slate-50 p-3 text-sm leading-relaxed text-slate-800">
              {!kind ? (
                <p className="text-slate-500">
                  {!file.audio
                    ? "이 형식은 미리 볼 수 없습니다. Finder에서 열어 주세요."
                    : view === "summary"
                      ? "요약이 아직 없습니다. 설정에서 '요약 생성'을 켜고 동기화하면 만들어집니다."
                      : "전사문이 아직 없습니다. 설정에서 '음성 자동 전사'를 켜고 동기화하면 만들어집니다."}
                </p>
              ) : text === null ? (
                <p className="text-slate-500">불러오는 중…</p>
              ) : kind === "summary" ? (
                <Markdown text={text} />
              ) : (
                <p className="whitespace-pre-wrap">{text.replace(/\n{3,}/g, "\n\n")}</p>
              )}
            </div>
          </>
        )}
      </section>
    </div>
  );
}
