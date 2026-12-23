import { useEffect, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { open } from "@tauri-apps/plugin-dialog";

type Rule = {
  id: number;
  source_type: string;
  folder_id: string;
  local_path: string;
  keep_hierarchy: boolean;
  interval_minutes: number;
  transcribe: boolean;
  filter: { extensions: string[]; max_size_mb: number; exclude: string[]; recent_days: number; export: "office" | "pdf" | "skip" };
};
type Status = { connected: boolean; email: string | null; has_client: boolean; syncing: boolean; rule: Rule };
type Log = { time: string; level: string; message: string };
type Progress = { current: number; total: number; name: string };

const input = "h-9 w-full rounded border border-slate-300 bg-white px-2 py-1.5 text-sm focus:border-blue-500 focus:outline-none";
const btn = "h-9 rounded bg-blue-600 px-3 text-sm font-medium text-white hover:bg-blue-700 disabled:opacity-50";
const btnGhost = "h-9 rounded border border-slate-300 bg-white px-3 text-sm hover:bg-slate-100 disabled:opacity-50";
const card = "shrink-0 rounded-lg border border-slate-200 bg-white p-4";
const toList = (s: string) => s.split(",").map((x) => x.trim()).filter(Boolean);

function Field({ label, children }: { label: string; children: React.ReactNode }) {
  return (
    <label className="block text-sm">
      <span className="mb-1 block text-slate-600">{label}</span>
      {children}
    </label>
  );
}

export default function App() {
  const [status, setStatus] = useState<Status | null>(null);
  const [rule, setRule] = useState<Rule | null>(null);
  const [client, setClient] = useState({ id: "", secret: "" });
  const [busy, setBusy] = useState(false); // OAuth in progress
  const [syncing, setSyncing] = useState(false);
  const [progress, setProgress] = useState<Progress | null>(null);
  const [logs, setLogs] = useState<Log[]>([]);
  const [error, setError] = useState("");
  const logBox = useRef<HTMLDivElement>(null);

  const refresh = () =>
    invoke<Status>("get_status").then((s) => {
      setStatus(s);
      setSyncing(s.syncing);
      setRule((r) => r ?? s.rule);
    });
  const call = (cmd: string, args?: Record<string, unknown>) =>
    invoke(cmd, args).then(() => setError(""), (e) => setError(String(e))).then(refresh);

  useEffect(() => {
    refresh().catch((e) => setError(String(e)));
    const subs = [
      listen<Omit<Log, "time">>("log", (e) =>
        setLogs((l) => [...l.slice(-499), { ...e.payload, time: new Date().toLocaleTimeString() }]),
      ),
      listen<Progress>("sync-progress", (e) => setProgress(e.payload)),
      listen<boolean>("sync-state", (e) => {
        setSyncing(e.payload);
        if (!e.payload) setProgress(null);
      }),
    ];
    return () => subs.forEach((p) => p.then((off) => off()));
  }, []);

  useEffect(() => logBox.current?.scrollTo(0, logBox.current.scrollHeight), [logs]);

  if (!status || !rule) return <p className="p-6 text-sm text-slate-500">{error || "불러오는 중..."}</p>;

  const filter = (patch: Partial<Rule["filter"]>) => setRule({ ...rule, filter: { ...rule.filter, ...patch } });
  const dirty = JSON.stringify(rule) !== JSON.stringify(status.rule);
  const connect = async () => {
    setBusy(true);
    await call("gdrive_connect", { clientId: client.id, clientSecret: client.secret });
    setBusy(false);
  };
  const pickFolder = async () => {
    const dir = await open({ directory: true });
    if (dir) setRule({ ...rule, local_path: dir });
  };

  return (
    <main className="flex h-screen flex-col gap-3 overflow-y-auto bg-slate-50 p-4 text-slate-900">
      <header className="flex shrink-0 items-center justify-between">
        <h1 className="text-lg font-semibold">OmniSync</h1>
        <button className={btn} disabled={syncing || dirty || !status.connected} onClick={() => call("sync_now")}>
          {syncing ? "동기화 중..." : "지금 동기화"}
        </button>
      </header>

      {error && <p role="alert" className="shrink-0 rounded border border-red-200 bg-red-50 px-3 py-2 text-sm text-red-700">{error}</p>}

      <section className={card}>
        <h2 className="mb-3 text-sm font-semibold">Google Drive 계정</h2>
        {status.connected ? (
          <div className="flex items-center justify-between text-sm">
            <span>
              <span className="mr-2 inline-block h-2 w-2 rounded-full bg-green-500" />
              연결됨{status.email && ` :: ${status.email}`}
            </span>
            <button className={btnGhost} disabled={syncing} onClick={() => call("gdrive_disconnect")}>연결 해제</button>
          </div>
        ) : (
          <div className="space-y-3">
            <p className="text-xs text-slate-500">
              Google Cloud Console에서 Drive API를 켜고, OAuth 클라이언트(유형: 데스크톱 앱)를 만들어 ID와 Secret을 입력하세요.
              값은 OS 키체인에만 저장됩니다.
            </p>
            <div className="grid grid-cols-2 gap-3">
              <Field label="OAuth 클라이언트 ID">
                <input className={input} value={client.id} onChange={(e) => setClient({ ...client, id: e.target.value })} />
              </Field>
              <Field label="OAuth 클라이언트 Secret">
                <input className={input} type="password" value={client.secret} onChange={(e) => setClient({ ...client, secret: e.target.value })} />
              </Field>
            </div>
            <button className={btn} disabled={busy || (!(client.id && client.secret) && !status.has_client)} onClick={connect}>
              {busy ? "브라우저에서 인증 대기 중..." : "Google 계정 연결"}
            </button>
          </div>
        )}
      </section>

      <section className={card}>
        <h2 className="mb-3 text-sm font-semibold">동기화 규칙</h2>
        <div className="grid grid-cols-2 gap-3">
          <Field label="Drive 폴더 ID 또는 URL">
            <input className={input} value={rule.folder_id} onChange={(e) => setRule({ ...rule, folder_id: e.target.value })} />
          </Field>
          <Field label="로컬 저장 경로">
            <div className="flex gap-2">
              <input className={input} value={rule.local_path} onChange={(e) => setRule({ ...rule, local_path: e.target.value })} />
              <button type="button" className={btnGhost + " shrink-0"} onClick={pickFolder}>선택</button>
            </div>
          </Field>
          <Field label="확장자 (쉼표 구분, 비우면 전체)">
            <input className={input} placeholder="mp3, wav, pdf" defaultValue={rule.filter.extensions.join(", ")} onChange={(e) => filter({ extensions: toList(e.target.value) })} />
          </Field>
          <Field label="제외 (경로에 포함된 문자열, 쉼표 구분)">
            <input className={input} placeholder="임시, backup" defaultValue={rule.filter.exclude.join(", ")} onChange={(e) => filter({ exclude: toList(e.target.value) })} />
          </Field>
        </div>
        <div className="mt-3 grid grid-cols-4 gap-3">
          <Field label="최대 크기 (MB)">
            <input className={input} type="number" min={0} value={rule.filter.max_size_mb} onChange={(e) => filter({ max_size_mb: Math.max(0, Math.floor(+e.target.value)) })} />
          </Field>
          <Field label="최근 N일만">
            <input className={input} type="number" min={0} value={rule.filter.recent_days} onChange={(e) => filter({ recent_days: Math.max(0, Math.floor(+e.target.value)) })} />
          </Field>
          <Field label="자동 동기화 주기 (분)">
            <input className={input} type="number" min={0} value={rule.interval_minutes} onChange={(e) => setRule({ ...rule, interval_minutes: Math.max(0, Math.floor(+e.target.value)) })} />
          </Field>
          <Field label="Google 문서">
            <select className={input + " select"} value={rule.filter.export} onChange={(e) => filter({ export: e.target.value as Rule["filter"]["export"] })}>
              <option value="office">Office 형식으로</option>
              <option value="pdf">PDF로</option>
              <option value="skip">건너뛰기</option>
            </select>
          </Field>
        </div>
        <p className="mt-1.5 text-xs text-slate-500">
          0 = 크기 제한 없음 · 전체 기간 · 수동 동기화. 최근 N일은 Drive에 추가되거나 수정된 날 기준입니다.
        </p>
        <div className="mt-3 flex items-center justify-between">
          <div className="flex items-center gap-5 text-sm">
            <label className="flex items-center gap-2">
              <input type="checkbox" checked={rule.keep_hierarchy} onChange={(e) => setRule({ ...rule, keep_hierarchy: e.target.checked })} />
              하위 폴더 구조 유지
            </label>
            <label className="flex items-center gap-2" title="notebooklm CLI 설치와 로그인이 필요합니다. 음성 옆에 .txt 로 저장됩니다.">
              <input type="checkbox" checked={rule.transcribe} onChange={(e) => setRule({ ...rule, transcribe: e.target.checked })} />
              음성 자동 전사 (NotebookLM)
            </label>
          </div>
          <button className={btn} disabled={!dirty} onClick={() => call("save_rule", { rule })}>
            {dirty ? "규칙 저장" : "저장됨"}
          </button>
        </div>
      </section>

      <section className={card.replace("shrink-0 ", "") + " flex min-h-40 flex-1 flex-col"}>
        <div className="mb-2 flex items-center justify-between">
          <h2 className="text-sm font-semibold">로그</h2>
          {progress && (
            <span className="flex items-center gap-2 truncate text-xs text-slate-500">
              <progress value={progress.current} max={progress.total} />
              {progress.current}/{progress.total} :: {progress.name}
            </span>
          )}
        </div>
        <div ref={logBox} className="min-h-0 flex-1 overflow-y-auto rounded bg-slate-900 p-2 font-mono text-xs text-slate-200" aria-live="polite">
          {logs.length === 0 && <p className="text-slate-500">아직 로그가 없습니다.</p>}
          {logs.map((l, i) => (
            <p key={i} className={l.level === "error" ? "text-red-400" : ""}>
              <span className="text-slate-500">{l.time}</span> {l.message}
            </p>
          ))}
        </div>
      </section>
    </main>
  );
}
