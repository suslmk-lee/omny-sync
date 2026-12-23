import { useEffect, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { Progress } from "./types";

type Entry = { id: number; at: Date; level: string; message: string };
const time = (d: Date) => d.toLocaleTimeString([], { hour: "2-digit", minute: "2-digit", second: "2-digit" });
const day = (d: Date) => `${d.getMonth() + 1}/${d.getDate()}`;

/**
 * The strip along the bottom: what the app is doing now, and (expanded) what it has done.
 * History comes from the database, so it survives closing the window and restarting.
 */
export default function Activity({ syncing, progress }: { syncing: boolean; progress: Progress | null }) {
  const [entries, setEntries] = useState<Entry[]>([]);
  const [open, setOpen] = useState(false);
  const [unseen, setUnseen] = useState(0); // errors since the panel was last open
  const box = useRef<HTMLDivElement>(null);
  const isOpen = useRef(false);
  isOpen.current = open;

  useEffect(() => {
    invoke<{ id: number; at: string; level: string; message: string }[]>("get_activity", { limit: 300 }).then((rows) =>
      // Stored in UTC as "YYYY-MM-DD HH:MM:SS".
      setEntries(rows.map((r) => ({ ...r, at: new Date(r.at.replace(" ", "T") + "Z") }))),
    );
    let live = -1; // ids for entries that arrive while the window is open
    const sub = listen<{ level: string; message: string }>("log", (e) => {
      setEntries((l) => [...l.slice(-499), { ...e.payload, id: live--, at: new Date() }]);
      if (e.payload.level === "error" && !isOpen.current) setUnseen((n) => n + 1);
    });
    return () => void sub.then((off) => off());
  }, []);

  useEffect(() => {
    if (open) box.current?.scrollTo(0, box.current.scrollHeight);
  }, [entries, open]);

  const last = entries[entries.length - 1];
  const today = day(new Date());
  return (
    <footer className="shrink-0 border-t border-slate-200 bg-white">
      {open && (
        <div ref={box} className="h-56 overflow-y-auto bg-slate-900 p-3 font-mono text-xs text-slate-200" aria-live="polite">
          {entries.length === 0 && <p className="text-slate-500">아직 활동 기록이 없습니다.</p>}
          {entries.map((e) => (
            <p key={e.id} className={e.level === "error" ? "text-red-400" : ""}>
              <span className="text-slate-500">{day(e.at) === today ? "" : `${day(e.at)} `}{time(e.at)}</span> {e.message}
            </p>
          ))}
        </div>
      )}
      <button
        className="flex h-9 w-full items-center gap-3 px-4 text-left text-xs text-slate-600 hover:bg-slate-50"
        aria-expanded={open}
        onClick={() => (setOpen(!open), setUnseen(0))}
      >
        <span className={`inline-block h-2 w-2 shrink-0 rounded-full ${syncing ? "animate-pulse bg-blue-600" : "bg-slate-300"}`} />
        {syncing && progress ? (
          <>
            <progress className="w-24 shrink-0" value={progress.current} max={progress.total} />
            <span className="min-w-0 flex-1 truncate">{progress.current}/{progress.total} :: {progress.name}</span>
          </>
        ) : (
          <span className={"min-w-0 flex-1 truncate" + (last?.level === "error" ? " text-red-600" : "")}>
            {syncing ? "작업 중…" : last ? `${time(last.at)} ${last.message}` : "대기 중"}
          </span>
        )}
        {unseen > 0 && <span className="shrink-0 rounded-full bg-red-100 px-2 py-0.5 font-medium text-red-700">오류 {unseen}</span>}
        <span className="shrink-0 text-slate-400">{open ? "활동 기록 닫기 ▾" : "활동 기록 ▴"}</span>
      </button>
    </footer>
  );
}
