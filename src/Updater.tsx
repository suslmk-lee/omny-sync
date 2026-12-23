import { useEffect, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { getVersion } from "@tauri-apps/api/app";
import { btn, btnGhost } from "./ui";

type Info = { version: string; current_version: string; notes: string | null; date: string | null };
type Progress = { phase: "downloading" | "installing" | "waiting" | "restarting"; downloaded?: number; total?: number | null };
type Phase =
  | { kind: "idle" }
  | { kind: "checking" }
  | { kind: "latest"; at: Date }
  | { kind: "available"; info: Info }
  | { kind: "working"; info: Info; progress: Progress }
  | { kind: "error"; message: string; retry: "check" | "install"; info?: Info };

const mb = (bytes: number) => (bytes / 1024 / 1024).toFixed(1);
const SEEN_KEY = "omnisync.version";

/**
 * The whole update flow: a version chip for the header and a panel that walks through
 * check → release notes → download → install → restart.
 */
export function useUpdater() {
  const [version, setVersion] = useState("");
  const [phase, setPhase] = useState<Phase>({ kind: "idle" });
  const [open, setOpen] = useState(false);
  const [updatedFrom, setUpdatedFrom] = useState<string | null>(null);
  const busy = useRef(false); // a check or install is in flight

  // `quiet` checks (on launch) only speak up when there is something to install.
  const check = async (quiet = false) => {
    if (busy.current) return;
    busy.current = true;
    if (!quiet) {
      setOpen(true);
      setPhase({ kind: "checking" });
    }
    try {
      const info = await invoke<Info | null>("check_update");
      if (info) {
        setPhase({ kind: "available", info });
        setOpen(true);
      } else if (!quiet) {
        setPhase({ kind: "latest", at: new Date() });
      }
    } catch (e) {
      if (!quiet) setPhase({ kind: "error", message: String(e), retry: "check" });
    } finally {
      busy.current = false;
    }
  };

  const install = async (info: Info) => {
    if (busy.current) return;
    busy.current = true;
    setPhase({ kind: "working", info, progress: { phase: "downloading", downloaded: 0, total: null } });
    try {
      await invoke("install_update"); // only returns on failure: success restarts the app
    } catch (e) {
      setPhase({ kind: "error", message: String(e), retry: "install", info });
    } finally {
      busy.current = false;
    }
  };

  useEffect(() => {
    getVersion().then((v) => {
      setVersion(v);
      const seen = localStorage.getItem(SEEN_KEY);
      if (seen && seen !== v) {
        setUpdatedFrom(seen);
        setOpen(true);
      }
      localStorage.setItem(SEEN_KEY, v);
    });
    check(true);
    const subs = [
      listen<Info>("update-available", (e) => {
        if (busy.current) return;
        setPhase({ kind: "available", info: e.payload });
        setOpen(true);
      }),
      listen("update-requested", () => check()),
      listen<Progress>("update-progress", (e) =>
        setPhase((p) => (p.kind === "working" ? { ...p, progress: e.payload } : p)),
      ),
    ];
    return () => subs.forEach((p) => p.then((off) => off()));
  }, []);

  const available = phase.kind === "available" || (phase.kind === "error" && phase.retry === "install");
  const close = () => {
    setOpen(false);
    setUpdatedFrom(null);
    if (phase.kind === "latest" || (phase.kind === "error" && phase.retry === "check")) setPhase({ kind: "idle" });
  };

  const chip = (
    <button
      className="flex h-7 w-fit items-center gap-1.5 rounded-full border border-slate-300 bg-white px-2.5 text-xs text-slate-600 hover:bg-slate-100"
      title={available ? "새 버전이 있습니다" : "업데이트 확인"}
      onClick={() => (available || phase.kind === "working" ? setOpen(true) : check())}
    >
      {available && <span className="h-2 w-2 rounded-full bg-blue-600" aria-label="업데이트 있음" />}
      v{version}
    </button>
  );

  let body: React.ReactNode = null;
  if (phase.kind === "checking") {
    body = <p className="text-sm text-slate-600">업데이트 확인 중…</p>;
  } else if (phase.kind === "latest") {
    body = (
      <Row actions={<button className={btnGhost} onClick={close}>닫기</button>}>
        <p className="text-sm font-medium">최신 버전을 사용 중입니다 :: v{version}</p>
        <p className="text-xs text-slate-500">{phase.at.toLocaleTimeString()} 확인</p>
      </Row>
    );
  } else if (phase.kind === "available") {
    const { info } = phase;
    body = (
      <>
        <Row
          actions={
            <>
              <button className={btnGhost} onClick={close}>나중에</button>
              <button className={btn} onClick={() => install(info)}>지금 업데이트</button>
            </>
          }
        >
          <p className="text-sm font-medium">새 버전 v{info.version} 사용 가능</p>
          <p className="text-xs text-slate-500">
            현재 v{info.current_version}
            {info.date && ` · ${new Date(info.date).toLocaleDateString()} 배포`} · 설치 후 자동으로 재시작합니다
          </p>
        </Row>
        {info.notes && (
          <div className="mt-3 max-h-28 overflow-y-auto whitespace-pre-wrap rounded bg-slate-50 p-2 text-xs text-slate-700">
            {info.notes}
          </div>
        )}
      </>
    );
  } else if (phase.kind === "working") {
    const { progress: p, info } = phase;
    const ratio = p.phase === "downloading" && p.total ? (p.downloaded ?? 0) / p.total : undefined;
    const label =
      p.phase === "downloading"
        ? `v${info.version} 다운로드 중…${p.total ? ` ${mb(p.downloaded ?? 0)} / ${mb(p.total)} MB` : ""}`
        : p.phase === "installing"
          ? "설치 중…"
          : p.phase === "waiting"
            ? "설치 완료. 진행 중인 동기화가 끝나면 재시작합니다."
            : "설치 완료. 재시작합니다…";
    body = (
      <>
        <p className="mb-2 text-sm font-medium">{label}</p>
        <div
          role="progressbar"
          aria-valuenow={ratio === undefined ? undefined : Math.round(ratio * 100)}
          aria-valuemin={0}
          aria-valuemax={100}
          className="h-2 overflow-hidden rounded-full bg-blue-100"
        >
          <div
            className={"h-full rounded-full bg-blue-600 transition-[width] " + (ratio === undefined ? "w-full animate-pulse" : "")}
            style={ratio === undefined ? undefined : { width: `${ratio * 100}%` }}
          />
        </div>
      </>
    );
  } else if (phase.kind === "error") {
    const { retry, info } = phase;
    body = (
      <Row
        actions={
          <>
            <button className={btnGhost} onClick={close}>닫기</button>
            <button className={btn} onClick={() => (retry === "install" && info ? install(info) : check())}>다시 시도</button>
          </>
        }
      >
        <p className="text-sm font-medium text-red-700">
          {retry === "install" ? "업데이트를 설치하지 못했습니다" : "업데이트를 확인하지 못했습니다"}
        </p>
        <p className="break-all text-xs text-slate-500">네트워크 연결을 확인한 뒤 다시 시도해 주세요. ({phase.message})</p>
      </Row>
    );
  } else if (updatedFrom) {
    body = (
      <Row actions={<button className={btnGhost} onClick={close}>닫기</button>}>
        <p className="text-sm font-medium">v{version}(으)로 업데이트되었습니다</p>
        <p className="text-xs text-slate-500">이전 버전 v{updatedFrom}</p>
      </Row>
    );
  }

  const panel = open && body && (
    <section className="shrink-0 rounded-lg border border-blue-200 bg-blue-50/60 p-3" aria-live="polite">
      {body}
    </section>
  );
  return { chip, panel, version, check: () => check() };
}

function Row({ children, actions }: { children: React.ReactNode; actions: React.ReactNode }) {
  return (
    <div className="flex items-center justify-between gap-3">
      <div className="min-w-0">{children}</div>
      <div className="flex shrink-0 gap-2">{actions}</div>
    </div>
  );
}
