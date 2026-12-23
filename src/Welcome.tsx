import { Overview, Page } from "./types";
import { btn, card } from "./ui";

/** First-run guide: the few steps between a fresh install and the first files arriving. */
export default function Welcome({ overview, hasFiles, canSync, onGo, onSync }: { overview: Overview; hasFiles: boolean; canSync: boolean; onGo: (p: Page) => void; onSync: () => void }) {
  const connected = overview.accounts.some((a) => a.connected);
  const hasRule = overview.rules.length > 0;
  const steps = [
    { done: connected, title: "저장소 계정 연결", text: "파일을 가져올 클라우드 저장소에 로그인합니다.", action: "소스 열기", run: () => onGo("sources") },
    { done: hasRule, title: "동기화 규칙 추가", text: "어느 폴더를 이 Mac의 어디로 가져올지 정합니다.", action: "소스 열기", run: () => onGo("sources") },
    { done: hasFiles, title: "첫 동기화", text: "규칙에 맞는 파일을 내려받습니다. 이후에는 정한 주기대로 알아서 돕니다.", action: "지금 동기화", run: onSync, blocked: !canSync },
  ];
  const next = steps.findIndex((s) => !s.done);
  return (
    <section className={card + " mx-auto w-full max-w-2xl"}>
      <h2 className="text-base font-semibold">OmniSync 시작하기</h2>
      <p className="mt-1 text-sm text-slate-600">클라우드 폴더의 파일을 이 Mac으로 가져오고, 녹음은 전사 · 요약까지 해 둡니다. 세 단계면 준비가 끝납니다.</p>
      <ol className="mt-4 space-y-2">
        {steps.map((s, i) => (
          <li key={s.title} className={`flex items-center gap-3 rounded-md border px-3 py-2.5 ${i === next ? "border-blue-200 bg-blue-50/60" : "border-slate-100"}`}>
            <span className={`flex h-6 w-6 shrink-0 items-center justify-center rounded-full text-xs font-semibold ${s.done ? "bg-green-500 text-white" : i === next ? "bg-blue-600 text-white" : "bg-slate-200 text-slate-600"}`}>
              {s.done ? "✓" : i + 1}
            </span>
            <div className="min-w-0 flex-1">
              <p className={"text-sm font-medium" + (s.done ? " text-slate-500" : "")}>{s.title}</p>
              <p className="text-xs text-slate-500">{s.text}</p>
            </div>
            {i === next && <button className={btn} disabled={s.blocked} onClick={s.run}>{s.action}</button>}
          </li>
        ))}
      </ol>
      <p className="mt-4 text-xs text-slate-500">
        녹음을 글로 바꾸려면 규칙에서 '음성 자동 전사'를 켜고, <button className="text-blue-700 hover:underline" onClick={() => onGo("processing")}>처리</button> 메뉴에서 전사 엔진이 준비됐는지 확인하세요.
      </p>
    </section>
  );
}
