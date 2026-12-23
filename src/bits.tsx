import { useEffect, useState } from "react";
import { btnGhost } from "./ui";

export const small = "h-7 shrink-0 rounded border border-slate-300 bg-white px-2 text-xs hover:bg-slate-100 disabled:opacity-50";

/** A button that asks for a second click before doing something that can't be undone. */
export function Confirm({ label, armedLabel = "한 번 더 누르면 실행", disabled, className = small, onConfirm }: { label: string; armedLabel?: string; disabled?: boolean; className?: string; onConfirm: () => void }) {
  const [armed, setArmed] = useState(false);
  useEffect(() => {
    if (!armed) return;
    const t = setTimeout(() => setArmed(false), 4000);
    return () => clearTimeout(t);
  }, [armed]);
  return (
    <button
      className={className + (armed ? " !border-red-300 !bg-red-50 !text-red-700" : "")}
      disabled={disabled}
      onClick={() => (armed ? (setArmed(false), onConfirm()) : setArmed(true))}
    >
      {armed ? armedLabel : label}
    </button>
  );
}

export function Copy({ text, label = "복사", className = btnGhost }: { text: string; label?: string; className?: string }) {
  const [done, setDone] = useState(false);
  useEffect(() => {
    if (!done) return;
    const t = setTimeout(() => setDone(false), 1500);
    return () => clearTimeout(t);
  }, [done]);
  return (
    <button className={className} onClick={() => navigator.clipboard.writeText(text).then(() => setDone(true))}>
      {done ? "복사됨" : label}
    </button>
  );
}

export function Field({ label, children }: { label: string; children: React.ReactNode }) {
  return (
    <label className="block text-sm">
      <span className="mb-1 block text-slate-600">{label}</span>
      {children}
    </label>
  );
}

export function Alert({ children }: { children: React.ReactNode }) {
  return children ? <p role="alert" className="rounded border border-red-200 bg-red-50 px-3 py-2 text-sm text-red-700">{children}</p> : null;
}

/** Green / red / grey status dot. */
export function Dot({ state }: { state: "ok" | "bad" | "off" }) {
  const color = { ok: "bg-green-500", bad: "bg-red-500", off: "bg-slate-300" }[state];
  return <span className={`inline-block h-2 w-2 shrink-0 rounded-full ${color}`} />;
}
