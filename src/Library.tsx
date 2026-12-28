import { useEffect, useRef, useState } from "react";
import { convertFileSrc, invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { Confirm, small } from "./bits";
import type { Destination } from "./Export";
import type { Rule } from "./types";
import { btn, btnGhost, card, input } from "./ui";

type Item = {
  rule_id: number;
  rule_name: string;
  path: string;
  name: string;
  size: number;
  modified: number;
  audio: boolean;
  transcript: boolean;
  summary: boolean;
  id: string | null;
  title: string | null;
  title_ai: string | null;
  title_edited: boolean;
  status: "processing" | "failed" | "pending" | null;
  error: string | null;
  deliveries: { id: number; destination_id: number; status: string; sent_at: number | null }[];
};
type View = "transcript" | "summary" | "chat";
type Chat = { state: "none" | "open" | "closed"; asking: string | null; messages: { role: "user" | "assistant"; text: string; at: number }[] };

/** Follow-up questions about one recording, answered by NotebookLM from its transcript. */
function Questions({ file, onError }: { file: Item; onError: (message: string) => void }) {
  const [chat, setChat] = useState<Chat | null>(null);
  const [question, setQuestion] = useState("");
  const [closing, setClosing] = useState(false);
  const end = useRef<HTMLDivElement>(null);
  const target = { ruleId: file.rule_id, path: file.path };

  // The app holds the question while NotebookLM answers, so it is still here after a look at
  // another tab or recording; "chat-changed" says an answer (or a failure) has arrived.
  const load = () => invoke<Chat>("get_chat", target).then(setChat, (e) => onError(String(e)));
  useEffect(() => {
    load();
    const sub = listen("chat-changed", load);
    return () => void sub.then((off) => off());
  }, []);
  const asking = chat?.asking ?? "";
  useEffect(() => end.current?.scrollIntoView({ block: "nearest" }), [chat, asking]);

  const ask = (e: React.FormEvent) => {
    e.preventDefault();
    const q = question.trim();
    if (!q || asking) return;
    setChat(chat && { ...chat, asking: q });
    setQuestion("");
    onError("");
    invoke<Chat>("ask_chat", { ...target, question: q }).then(setChat, (err) => (onError(String(err)), setQuestion(q), load()));
  };
  const close = () => {
    setClosing(true);
    invoke<Chat>("close_chat", target).then(setChat, (e) => onError(String(e))).finally(() => setClosing(false));
  };

  if (!chat) return <p className="p-3 text-sm text-slate-500">불러오는 중…</p>;
  return (
    <div className="flex min-h-0 flex-1 flex-col">
      <div className="min-h-0 flex-1 space-y-3 overflow-y-auto rounded bg-slate-50 p-3 text-sm leading-relaxed text-slate-800">
        {chat.messages.length === 0 && !asking && (
          <p className="text-slate-500">
            {file.transcript
              ? "이 녹음에 대해 더 묻고 싶은 것을 적어 보세요. 첫 질문 때 전사문을 NotebookLM에 올리고, 이어지는 질문은 앞의 대화를 기억합니다."
              : "전사문이 있어야 질문할 수 있습니다."}
          </p>
        )}
        {chat.messages.map((m, i) =>
          m.role === "user" ? (
            <p key={i} className="ml-auto w-fit max-w-[85%] whitespace-pre-wrap rounded-lg bg-blue-600 px-3 py-1.5 text-white">{m.text}</p>
          ) : (
            <div key={i} className="max-w-[92%] rounded-lg border border-slate-200 bg-white px-3 py-2">
              <Markdown text={m.text} />
            </div>
          ),
        )}
        {asking && (
          <>
            <p className="ml-auto w-fit max-w-[85%] whitespace-pre-wrap rounded-lg bg-blue-600 px-3 py-1.5 text-white">{asking}</p>
            <p className="animate-pulse text-slate-500">{chat.state === "none" ? "전사문을 NotebookLM에 올리고 답을 기다리는 중…" : "NotebookLM의 답을 기다리는 중…"}</p>
          </>
        )}
        <div ref={end} />
      </div>
      {chat.state === "closed" ? (
        <p className="mt-3 rounded border border-slate-200 bg-slate-50 px-3 py-2 text-sm text-slate-600">NotebookLM 세션을 삭제해 더 질문할 수 없습니다. 위 대화는 이 Mac에 남아 있습니다.</p>
      ) : (
        <>
          <form className="mt-3 flex gap-2" onSubmit={ask}>
            <input
              className={input}
              placeholder={file.transcript ? "예: 결정된 일정만 표로 정리해 줘" : "전사문이 있어야 질문할 수 있습니다"}
              value={question}
              maxLength={2000}
              disabled={!file.transcript || !!asking || closing}
              onChange={(e) => setQuestion(e.target.value)}
            />
            <button className={btn} disabled={!file.transcript || !question.trim() || !!asking || closing}>{asking ? "답변 중…" : "질문"}</button>
          </form>
          {chat.state === "open" && (
            <div className="mt-2 flex items-center justify-between gap-3 text-xs text-slate-500">
              <span>이 녹음의 전사문이 내 NotebookLM에 남아 있습니다. 세션을 삭제하면 NotebookLM에서 지워지고, 더 질문할 수 없습니다.</span>
              <Confirm label={closing ? "삭제 중…" : "세션 삭제"} armedLabel="한 번 더 누르면 삭제 (되돌릴 수 없음)" disabled={!!asking || closing} onConfirm={close} />
            </div>
          )}
        </>
      )}
    </div>
  );
}

const size = (b: number) => (b >= 1048576 ? `${(b / 1048576).toFixed(1)} MB` : `${Math.max(1, Math.round(b / 1024))} KB`);
const when = (secs: number) => {
  const d = new Date(secs * 1000);
  return `${d.getMonth() + 1}/${d.getDate()} ${String(d.getHours()).padStart(2, "0")}:${String(d.getMinutes()).padStart(2, "0")}`;
};
const isText = (f: Item) => /\.(txt|md)$/i.test(f.name);
const keyOf = (f: Item) => `${f.rule_id}:${f.path}`;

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

const chip = "shrink-0 whitespace-nowrap rounded px-1.5 py-0.5 text-[10px] font-medium";

function Status({ status }: { status: Item["status"] }) {
  if (status === "processing") return <span className={chip + " animate-pulse bg-blue-600 text-white"}>처리 중</span>;
  if (status === "failed") return <span className={chip + " bg-red-100 text-red-700"}>실패</span>;
  if (status === "pending") return <span className={chip + " bg-slate-200 text-slate-600"}>전사 전</span>;
  return null;
}

/**
 * Everything the rules have brought in, with titles, transcripts and summaries.
 * `stamp` changes whenever the list should be re-read.
 */
export default function Library({ stamp, syncing, rules: allRules, onSetup }: { stamp: number; syncing: boolean; rules: Rule[]; onSetup: () => void }) {
  const hasRules = allRules.length > 0;
  const [files, setFiles] = useState<Item[] | null>(null);
  const [error, setError] = useState("");
  const [notice, setNotice] = useState("");
  const [query, setQuery] = useState("");
  const [ruleFilter, setRuleFilter] = useState(0); // 0 = every rule
  const [selected, setSelected] = useState<string | null>(null);
  const [view, setView] = useState<View>("summary");
  const [text, setText] = useState<string | null>(null); // null = loading
  const [copied, setCopied] = useState(false);
  const [draft, setDraft] = useState<string | null>(null); // title being edited
  const [busy, setBusy] = useState(false);
  const [local, setLocal] = useState(0); // re-read after an edit made here
  const [destinations, setDestinations] = useState<Destination[]>([]);
  // Recordings whose transcript or summary contains the search words, with the words around them.
  const [hits, setHits] = useState<Map<string, { found_in: string; snippet: string }>>(new Map());

  useEffect(() => {
    if (query.trim().length < 2) return setHits(new Map());
    let stale = false;
    const timer = setTimeout(() => {
      invoke<{ rule_id: number; path: string; found_in: string; snippet: string }[]>("search_library", { query }).then(
        (found) => !stale && setHits(new Map(found.map((h) => [`${h.rule_id}:${h.path}`, h]))),
        () => {},
      );
    }, 250);
    return () => (clearTimeout(timer), void (stale = true));
  }, [query, stamp]);
  const list = useRef<HTMLUListElement>(null);

  useEffect(() => {
    invoke<Destination[]>("list_destinations").then((d) => setDestinations(d.filter((x) => x.enabled)), () => {});
  }, [stamp]);

  useEffect(() => {
    invoke<Item[]>("list_local_files").then(
      (f) => (setFiles(f), setError("")),
      (e) => (setFiles([]), setError(String(e))),
    );
  }, [stamp, local]);

  const file = files?.find((f) => keyOf(f) === selected) ?? null;
  // Open on the newest file instead of an empty pane (also when the selected one disappears).
  useEffect(() => {
    if (files?.length && !file) pick(shown[0] ?? files[0]);
  }, [files]);
  const rules = [...new Map((files ?? []).map((f) => [f.rule_id, f.rule_name])).entries()];
  // What can be shown for this file, and under which reader kind.
  const kind = !file ? null : file.audio ? (view === "chat" ? null : view === "summary" ? file.summary && "summary" : file.transcript && "transcript") : isText(file) && "self";
  // Re-read the text when the file's results change, not on every list refresh.
  const version = file ? `${keyOf(file)}|${kind}|${file.transcript}|${file.summary}|${file.status}` : "";

  useEffect(() => {
    setCopied(false);
    if (!file || !kind) return setText("");
    let stale = false;
    setText(null);
    invoke<string>("read_local_text", { ruleId: file.rule_id, path: file.path, kind }).then(
      (t) => !stale && setText(t),
      (e) => !stale && setText(`불러오지 못했습니다: ${e}`),
    );
    return () => void (stale = true);
  }, [version]);

  const q = query.trim().toLowerCase();
  const shown =
    files?.filter((f) => (!ruleFilter || f.rule_id === ruleFilter) && (!q || f.path.toLowerCase().includes(q) || f.title?.toLowerCase().includes(q) || hits.has(keyOf(f)))) ?? [];
  const audioSrc = (f: Item) => {
    const root = allRules.find((r) => r.id === f.rule_id)?.local_path;
    return root ? convertFileSrc(`${root.replace(/\/$/, "")}/${f.path}`) : "";
  };

  const pick = (f: Item) => {
    setSelected(keyOf(f));
    setDraft(null);
    setNotice("");
    // Open on the summary when there is one: that is what people want to read first.
    setView(f.summary || !f.transcript ? "summary" : "transcript");
  };
  const move = (e: React.KeyboardEvent) => {
    if (e.key !== "ArrowDown" && e.key !== "ArrowUp") return;
    e.preventDefault();
    const i = shown.findIndex((f) => keyOf(f) === selected);
    const next = shown[Math.min(shown.length - 1, Math.max(0, i + (e.key === "ArrowDown" ? 1 : -1)))];
    if (!next) return;
    pick(next);
    list.current?.querySelector(`[data-key="${CSS.escape(keyOf(next))}"]`)?.scrollIntoView({ block: "nearest" });
  };
  const run = (cmd: string, args: Record<string, unknown>) => {
    setBusy(true); // one action at a time: a second click must not send or reprocess twice
    return invoke(cmd, args).then(() => setNotice(""), (e) => setNotice(String(e))).then(() => (setBusy(false), setLocal((n) => n + 1)));
  };
  const target = file && { ruleId: file.rule_id, path: file.path };
  const saveTitle = (title: string) => target && run("set_title", { ...target, title }).then(() => setDraft(null));
  const reprocess = (what: "transcript" | "summary" | "retry") => target && run("reprocess_file", { ...target, what });
  const copy = () => navigator.clipboard.writeText(text ?? "").then(() => setCopied(true));
  const sendTo = (d: Destination) => target && run("send_now", { destinationId: d.id, ...target });
  const sentLabel = (d: Destination) => {
    const sent = file?.deliveries.find((x) => x.destination_id === d.id);
    if (!sent) return d.name;
    const state = { sent: `전송됨 ${sent.sent_at ? when(sent.sent_at) : ""}`, pending: "승인 대기", failed: "재시도 예정", stopped: "실패", unknown: "결과 불명", skipped: "보내지 않음", sending: "전송 중" }[sent.status];
    return `${d.name} · ${state ?? sent.status}`;
  };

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
    <div className="grid min-h-0 flex-1 grid-cols-[19rem_minmax(0,1fr)] gap-3">
      <section className={card + " flex min-h-0 flex-col !p-0"}>
        <div className="space-y-2 border-b border-slate-200 p-2">
          <input className={input} type="search" placeholder="제목 · 파일 이름 · 내용 검색" value={query} onChange={(e) => setQuery(e.target.value)} />
          {rules.length > 1 && (
            <select className={input + " select"} aria-label="규칙으로 거르기" value={ruleFilter} onChange={(e) => setRuleFilter(+e.target.value)}>
              <option value={0}>모든 규칙</option>
              {rules.map(([id, name]) => (
                <option key={id} value={id}>{name}</option>
              ))}
            </select>
          )}
        </div>
        <ul ref={list} className="min-h-0 flex-1 overflow-y-auto focus:outline-none" tabIndex={0} onKeyDown={move} aria-label="동기화된 파일">
          {shown.map((f) => (
            <li key={keyOf(f)} data-key={keyOf(f)}>
              <button
                tabIndex={-1}
                className={`block w-full border-b border-slate-100 px-3 py-2 text-left hover:bg-slate-50 ${keyOf(f) === selected ? "bg-blue-50 hover:bg-blue-50" : ""}`}
                onClick={() => pick(f)}
              >
                <span className="flex items-center gap-2">
                  <span className="min-w-0 flex-1 truncate text-sm font-medium" title={f.title ?? f.name}>{f.title ?? f.name}</span>
                  <Status status={f.status} />
                </span>
                {f.title && <span className="mt-0.5 block truncate text-xs text-slate-500" title={f.path}>{f.name}</span>}
                {hits.has(keyOf(f)) && (
                  <span className="mt-1 line-clamp-2 block rounded bg-amber-50 px-1.5 py-1 text-xs text-slate-600">
                    <span className="font-medium text-amber-800">{hits.get(keyOf(f))!.found_in === "summary" ? "요약" : "전사"}</span> {hits.get(keyOf(f))!.snippet}
                  </span>
                )}
                <span className="mt-1 flex items-center gap-1.5 text-xs text-slate-500">
                  <span className="min-w-0 flex-1 truncate">
                    {when(f.modified)} · {size(f.size)}
                    {rules.length > 1 && ` · ${f.rule_name}`}
                  </span>
                  {f.transcript && <span className={chip + " bg-blue-100 text-blue-700"}>전사</span>}
                  {f.summary && <span className={chip + " bg-blue-100 text-blue-700"}>요약</span>}
                </span>
              </button>
            </li>
          ))}
          {files && shown.length === 0 && (
            <li className="p-4 text-sm text-slate-500">
              {error || (query || ruleFilter ? "조건에 맞는 파일이 없습니다." : hasRules ? "아직 받은 파일이 없습니다. '지금 동기화'를 눌러 받아 보세요." : "가져올 곳이 아직 없습니다.")}
              {!hasRules && !error && (
                <button className={btn + " mt-3 block"} onClick={onSetup}>소스 연결하기</button>
              )}
            </li>
          )}
          {!files && <li className="p-4 text-sm text-slate-500">불러오는 중…</li>}
        </ul>
        <p className="border-t border-slate-200 px-3 py-1.5 text-xs text-slate-500">{files ? `${shown.length}개 · ↑↓ 키로 이동` : ""}</p>
      </section>

      <section className={card + " flex min-h-0 flex-col"}>
        {!file ? (
          <p className="m-auto text-sm text-slate-500">왼쪽에서 파일을 선택하세요.</p>
        ) : (
          <>
            <div className="mb-3 flex items-start justify-between gap-3">
              <div className="min-w-0 flex-1">
                {draft !== null ? (
                  <form className="flex gap-2" onSubmit={(e) => (e.preventDefault(), saveTitle(draft))}>
                    <input
                      autoFocus
                      className={input}
                      maxLength={120}
                      placeholder="제목 (비우면 AI 제목으로 되돌립니다)"
                      value={draft}
                      onChange={(e) => setDraft(e.target.value)}
                      onKeyDown={(e) => e.key === "Escape" && setDraft(null)}
                    />
                    <button className={btn} type="submit">저장</button>
                    <button className={btnGhost} type="button" onClick={() => setDraft(null)}>취소</button>
                  </form>
                ) : (
                  <div className="flex items-start gap-2">
                    <h2 className="line-clamp-2 text-base font-semibold leading-snug" title={file.title ?? file.name}>{file.title ?? file.name}</h2>
                    {file.audio && (
                      <button className={small} onClick={() => setDraft(file.title ?? "")}>제목 수정</button>
                    )}
                    {file.title_edited && file.title_ai && (
                      <button className="shrink-0 text-xs text-blue-700 hover:underline" title={file.title_ai} onClick={() => saveTitle("")}>AI 제목으로</button>
                    )}
                  </div>
                )}
                <p className="mt-0.5 truncate text-xs text-slate-500" title={file.path}>
                  {when(file.modified)} · {size(file.size)} · {file.rule_name} · {file.path}
                </p>
              </div>
              {draft === null && (
                <div className="flex shrink-0 gap-2">
                  {kind && text && <button className={btnGhost} onClick={copy}>{copied ? "복사됨" : "복사"}</button>}
                  <button className={btnGhost} onClick={() => invoke("reveal_local_file", { ruleId: file.rule_id, path: file.path })}>Finder에서 보기</button>
                </div>
              )}
            </div>

            {file.audio && audioSrc(file) && <audio key={keyOf(file)} className="mb-3 h-9 w-full" controls preload="none" src={audioSrc(file)} />}

            {notice && <p role="alert" className="mb-3 rounded border border-red-200 bg-red-50 px-3 py-2 text-sm text-red-700">{notice}</p>}
            {file.status === "processing" && (
              <p className="mb-3 animate-pulse rounded border border-blue-200 bg-blue-50 px-3 py-2 text-sm text-blue-800">NotebookLM에서 처리하는 중입니다…</p>
            )}
            {file.status === "failed" && (
              <div className="mb-3 flex items-center justify-between gap-3 rounded border border-red-200 bg-red-50 px-3 py-2 text-sm text-red-700">
                <span className="min-w-0 break-words">처리하지 못했습니다. {file.error}</span>
                <button className={small} disabled={syncing || busy} onClick={() => reprocess("retry")}>다시 시도</button>
              </div>
            )}
            {file.status === "pending" && (
              <div className="mb-3 flex items-center justify-between gap-3 rounded border border-slate-200 bg-slate-50 px-3 py-2 text-sm text-slate-600">
                <span>아직 전사 · 요약하지 않은 녹음입니다. 규칙의 기간 조건에 드는 녹음은 다음 동기화 때 자동으로 처리됩니다.</span>
                <button className={small} disabled={syncing || busy} onClick={() => reprocess("retry")}>지금 만들기</button>
              </div>
            )}

            {file.audio && (
              <div className="mb-3 flex items-center justify-between gap-3">
                <div role="tablist" className="flex w-fit gap-1 rounded-md bg-slate-100 p-1">
                  {tab("summary", "요약", file.summary)}
                  {tab("transcript", "전사", file.transcript)}
                  {tab("chat", "질문", file.transcript)}
                </div>
                {view === "summary" && file.summary && <Confirm label="요약 다시 만들기" disabled={syncing || busy} onConfirm={() => reprocess("summary")} />}
                {view === "transcript" && file.transcript && <Confirm label="다시 전사" disabled={syncing || busy} onConfirm={() => reprocess("transcript")} />}
              </div>
            )}
            {file.summary && destinations.length > 0 && (
              <div className="mb-3 flex flex-wrap items-center gap-2 text-xs text-slate-500">
                보내기
                {destinations.map((d) => (
                  <Confirm
                    key={d.id}
                    label={sentLabel(d)}
                    armedLabel={file.deliveries.some((x) => x.destination_id === d.id && x.status === "sent") ? "이미 보냈습니다. 한 번 더 누르면 다시 전송" : `한 번 더 누르면 ${d.name}(으)로 전송`}
                    disabled={syncing || busy}
                    onConfirm={() => sendTo(d)}
                  />
                ))}
              </div>
            )}
            {file.audio && view === "chat" ? (
              <Questions key={keyOf(file)} file={file} onError={setNotice} />
            ) : (
            <div className="min-h-0 flex-1 overflow-y-auto rounded bg-slate-50 p-3 text-sm leading-relaxed text-slate-800">
              {!kind ? (
                <p className="text-slate-500">
                  {!file.audio
                    ? "이 형식은 미리 볼 수 없습니다. Finder에서 열어 주세요."
                    : view === "summary"
                      ? "요약이 아직 없습니다. 소스의 규칙에서 '요약 생성'을 켜면 만들어집니다."
                      : "전사문이 아직 없습니다. 소스의 규칙에서 '음성 자동 전사'를 켜면 만들어집니다."}
                </p>
              ) : text === null ? (
                <p className="text-slate-500">불러오는 중…</p>
              ) : kind === "summary" ? (
                <Markdown text={text} />
              ) : (
                <p className="whitespace-pre-wrap">{text.replace(/\n{3,}/g, "\n\n")}</p>
              )}
            </div>
            )}
          </>
        )}
      </section>
    </div>
  );
}
