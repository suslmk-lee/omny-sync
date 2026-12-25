import { useEffect, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import icon from "./icon.png";
import Activity from "./Activity";
import Export from "./Export";
import { Alert } from "./bits";
import Library from "./Library";
import Processing from "./Processing";
import Sources from "./Sources";
import { Overview, Page, Progress } from "./types";
import { useUpdater } from "./Updater";
import Welcome from "./Welcome";
import { btn, btnGhost, card } from "./ui";

const PAGES: { id: Page; label: string; hint: string; icon: string }[] = [
  { id: "library", label: "보관함", hint: "받은 파일과 전사 · 요약", icon: "M4 5h16M4 12h16M4 19h10" },
  { id: "sources", label: "소스", hint: "저장소 계정과 동기화 규칙", icon: "M7 18a4 4 0 0 1-.6-7.96A5.5 5.5 0 0 1 17.2 9.1 4.5 4.5 0 0 1 17 18H7Z" },
  { id: "processing", label: "처리", hint: "전사 · 제목 · 요약", icon: "M4 12h2M8 7v10M12 4v16M16 8v8M20 11v2" },
  { id: "export", label: "내보내기", hint: "Slack · 메일 · Mate로 보내기와 API", icon: "M12 15V4m0 0L8 8m4-4 4 4M5 14v4a1 1 0 0 0 1 1h12a1 1 0 0 0 1-1v-4" },
  { id: "settings", label: "설정", hint: "앱 정보와 업데이트", icon: "M5 7h9m4 0h1M5 12h2m4 0h8M5 17h11m4 0h-1M16 5v4M9 10v4M18 15v4" },
];

export default function App() {
  const [overview, setOverview] = useState<Overview | null>(null);
  const [page, setPage] = useState<Page>("library");
  const [syncing, setSyncing] = useState(false);
  const [progress, setProgress] = useState<Progress | null>(null);
  const [stamp, setStamp] = useState(0); // bumped when the synced folders may have changed
  const [error, setError] = useState("");
  const [waiting, setWaiting] = useState(0); // deliveries awaiting approval
  const [fileCount, setFileCount] = useState<number | null>(null); // null = not known yet
  const [prefs, setPrefs] = useState<{ autostart: boolean; notifications: boolean } | null>(null);
  const updater = useUpdater();

  const refresh = () =>
    invoke<Overview>("get_overview").then(
      (o) => (setOverview(o), setSyncing(o.syncing)),
      (e) => setError(String(e)),
    );
  const sync = (ruleId?: number) => invoke("sync_now", { ruleId: ruleId ?? null }).then(() => setError(""), (e) => setError(String(e)));

  const countWaiting = () => invoke<{ status: string }[]>("list_deliveries").then((d) => setWaiting(d.filter((x) => x.status === "pending").length), () => {});

  useEffect(() => {
    refresh();
    countWaiting();
    invoke<{ autostart: boolean; notifications: boolean }>("get_preferences").then(setPrefs, () => {});
    const subs = [
      listen("overview-changed", refresh),
      listen("deliveries-changed", countWaiting),
      listen<Progress>("sync-progress", (e) => setProgress(e.payload)),
      listen("files-changed", () => setStamp((n) => n + 1)),
      listen<boolean>("sync-state", (e) => {
        setSyncing(e.payload);
        if (!e.payload) {
          setProgress(null);
          setStamp((n) => n + 1);
        }
      }),
    ];
    return () => subs.forEach((p) => p.then((off) => off()));
  }, []);

  useEffect(() => {
    invoke<unknown[]>("list_local_files").then((f) => setFileCount(f.length), () => setFileCount(0));
  }, [stamp]);
  const setPref = (cmd: string, enabled: boolean) => invoke<{ autostart: boolean; notifications: boolean }>(cmd, { enabled }).then(setPrefs, (e) => setError(String(e)));

  if (!overview) return <p className="p-6 text-sm text-slate-500">{error || "불러오는 중…"}</p>;

  const current = PAGES.find((p) => p.id === page)!;
  const disconnected = overview.accounts.filter((a) => !a.connected).length;
  const runnable = overview.rules.some((r) => r.enabled && overview.accounts.find((a) => a.id === r.account_id)?.connected);
  const go = (p: Page) => (setPage(p), setError(""), p === "library" && setStamp((n) => n + 1), p === "sources" && refresh());

  return (
    <div className="flex h-screen bg-slate-50 text-slate-900">
      <aside className="flex w-48 shrink-0 flex-col border-r border-slate-200 bg-white">
        <h1 className="flex h-14 items-center gap-2 px-4 text-base font-semibold">
          <img src={icon} alt="" className="h-7 w-7" />
          OmniSync
        </h1>
        <nav className="flex flex-col gap-0.5 px-2" aria-label="주 메뉴">
          {PAGES.map((p) => (
            <button
              key={p.id}
              aria-current={page === p.id ? "page" : undefined}
              className={`flex h-9 items-center gap-2.5 rounded-md px-2.5 text-sm ${page === p.id ? "bg-blue-50 font-medium text-blue-700" : "text-slate-700 hover:bg-slate-100"}`}
              onClick={() => go(p.id)}
            >
              <svg viewBox="0 0 24 24" className="h-[18px] w-[18px] shrink-0" fill="none" stroke="currentColor" strokeWidth="1.7" strokeLinecap="round" strokeLinejoin="round" aria-hidden>
                <path d={p.icon} />
              </svg>
              <span className="flex-1 text-left">{p.label}</span>
              {p.id === "processing" && overview.engine_problem && <span className="h-2 w-2 rounded-full bg-amber-500" title="전사 엔진을 확인해 주세요" />}
              {p.id === "sources" && disconnected > 0 && <span className="h-2 w-2 rounded-full bg-amber-500" title="연결되지 않은 계정이 있습니다" />}
              {p.id === "export" && waiting > 0 && (
                <span className="rounded-full bg-blue-600 px-1.5 text-[10px] font-semibold leading-4 text-white" title="승인을 기다리는 전송이 있습니다">{waiting}</span>
              )}
            </button>
          ))}
        </nav>
        <div className="mt-auto p-3">{updater.chip}</div>
      </aside>

      <div className="flex min-w-0 flex-1 flex-col">
        <header className="flex h-14 shrink-0 items-center justify-between gap-3 border-b border-slate-200 bg-white px-5">
          <div className="min-w-0">
            <h2 className="text-base font-semibold">{current.label}</h2>
            <p className="truncate text-xs text-slate-500">{current.hint}</p>
          </div>
          <button className={btn} disabled={syncing || !runnable} title={runnable ? "사용 중인 모든 규칙을 동기화합니다" : "연결된 계정의 규칙이 없습니다"} onClick={() => sync()}>
            {syncing ? "동기화 중…" : "지금 동기화"}
          </button>
        </header>

        <main className="flex min-h-0 flex-1 flex-col gap-3 overflow-y-auto p-4">
          {updater.panel}
          <Alert>{error}</Alert>
          {overview.engine_problem && page !== "processing" && (
            <div className="flex shrink-0 items-center justify-between gap-3 rounded border border-amber-200 bg-amber-50 px-3 py-2 text-sm text-amber-900">
              <span>전사를 진행할 수 없습니다. 전사 엔진(NotebookLM)의 설치와 로그인 상태를 확인해 주세요.</span>
              <button className={btnGhost + " !h-7 !px-2 !text-xs"} onClick={() => go("processing")}>처리에서 확인</button>
            </div>
          )}
          {disconnected > 0 && overview.rules.some((r) => r.enabled && !overview.accounts.find((a) => a.id === r.account_id)?.connected) && page !== "sources" && (
            <div className="flex shrink-0 items-center justify-between gap-3 rounded border border-amber-200 bg-amber-50 px-3 py-2 text-sm text-amber-900">
              <span>저장소 로그인이 만료되었거나 끊겼습니다. 다시 연결할 때까지 그 계정의 규칙은 동기화되지 않습니다.</span>
              <button className={btnGhost + " !h-7 !px-2 !text-xs"} onClick={() => go("sources")}>소스에서 다시 연결</button>
            </div>
          )}
          {page === "library" && fileCount === 0 && <Welcome overview={overview} hasFiles={false} canSync={runnable && !syncing} onGo={go} onSync={() => sync()} />}
          {page === "library" && fileCount !== 0 && <Library stamp={stamp} syncing={syncing} rules={overview.rules} onSetup={() => go("sources")} />}
          {page === "sources" && <Sources overview={overview} syncing={syncing} refresh={refresh} onSync={sync} />}
          {page === "processing" && <Processing />}
          {page === "export" && <Export rules={overview.rules} />}
          {page === "settings" && (
            <>
              <section className={card + " flex items-center justify-between gap-4"}>
                <div>
                  <h2 className="text-sm font-semibold">OmniSync v{updater.version}</h2>
                  <p className="mt-1 text-xs text-slate-500">창을 열 때와 6시간마다 새 버전을 확인합니다. 설치는 직접 누를 때만 합니다.</p>
                </div>
                <button className={btnGhost} onClick={updater.check}>업데이트 확인</button>
              </section>
              {prefs && (
                <section className={card}>
                  <h2 className="mb-3 text-sm font-semibold">일반</h2>
                  <label className="flex items-start gap-3 text-sm">
                    <input type="checkbox" className="mt-1" checked={prefs.autostart} onChange={(e) => setPref("set_autostart", e.target.checked)} />
                    <span>
                      Mac을 켤 때 자동으로 실행
                      <span className="block text-xs text-slate-500">로그인하면 창 없이 메뉴 막대에서 시작해, 정한 주기대로 동기화합니다.</span>
                    </span>
                  </label>
                  <label className="mt-3 flex items-start gap-3 text-sm">
                    <input type="checkbox" className="mt-1" checked={prefs.notifications} onChange={(e) => setPref("set_notifications", e.target.checked)} />
                    <span>
                      알림 받기
                      <span className="block text-xs text-slate-500">새 파일과 요약, 전송 승인 대기, 로그인 만료나 전송 실패를 알립니다. 녹음 내용은 알림에 넣지 않으며, 창을 보고 있을 때는 알리지 않습니다.</span>
                    </span>
                  </label>
                </section>
              )}
              <section className={card}>
                <h2 className="text-sm font-semibold">동작 방식</h2>
                <ul className="mt-2 list-disc space-y-1 pl-5 text-sm text-slate-600">
                  <li>창을 닫아도 메뉴 막대에서 계속 실행됩니다. 완전히 끝내려면 메뉴 막대 아이콘의 '종료'를 누르세요.</li>
                  <li>가져오기는 한 방향입니다. 원격에서 지워진 파일도 로컬에는 남고, 로컬에서 한 변경은 원격에 반영되지 않습니다.</li>
                  <li>계정 로그인 정보와 API 토큰은 OS 키체인에, 규칙과 기록은 이 Mac의 앱 데이터 폴더에 저장됩니다.</li>
                </ul>
              </section>
            </>
          )}
        </main>

        <Activity syncing={syncing} progress={progress} />
      </div>
    </div>
  );
}
