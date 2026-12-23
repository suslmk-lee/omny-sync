import { useEffect, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { btn, btnGhost, card, input } from "./ui";

type ApiStatus = { enabled: boolean; port: number; running: boolean; token: string | null; error: string | null };

function Copy({ text, label = "복사" }: { text: string; label?: string }) {
  const [done, setDone] = useState(false);
  useEffect(() => {
    if (!done) return;
    const t = setTimeout(() => setDone(false), 1500);
    return () => clearTimeout(t);
  }, [done]);
  return (
    <button className={btnGhost} onClick={() => navigator.clipboard.writeText(text).then(() => setDone(true))}>
      {done ? "복사됨" : label}
    </button>
  );
}

const ENDPOINTS = [
  ["GET /v1/recordings", "녹음 목록. ?q=검색어, ?since=2026-12-23T00:00:00Z"],
  ["GET /v1/recordings/{id}", "제목 · 전사 · 요약 전체"],
  ["GET /v1/recordings/{id}/transcript", "전사문 (text/plain)"],
  ["GET /v1/recordings/{id}/summary", "요약 (text/markdown)"],
  ["GET /v1/health", "동작 확인과 앱 버전"],
];

/** Settings and usage guide for the local read-only API. */
export default function Api() {
  const [status, setStatus] = useState<ApiStatus | null>(null);
  const [port, setPort] = useState(0);
  const [show, setShow] = useState(false);
  const [renewing, setRenewing] = useState(false);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");

  const apply = (s: ApiStatus) => (setStatus(s), setPort(s.port), setError(""));
  const call = (cmd: string, args?: Record<string, unknown>) => {
    setBusy(true);
    return invoke<ApiStatus>(cmd, args)
      .then(apply, (e) => setError(String(e)))
      .finally(() => setBusy(false));
  };
  useEffect(() => void call("get_api"), []);

  if (!status) return <p className="p-2 text-sm text-slate-500">{error || "불러오는 중…"}</p>;

  const base = `http://127.0.0.1:${status.port}`;
  const curl = `curl -H "Authorization: Bearer ${status.token ?? "<토큰>"}" ${base}/v1/recordings`;

  return (
    <div className="flex min-h-0 flex-1 flex-col gap-3 overflow-y-auto">
      <section className={card}>
        <div className="flex items-start justify-between gap-4">
          <div>
            <h2 className="text-sm font-semibold">로컬 API</h2>
            <p className="mt-1 text-xs text-slate-500">
              이 Mac의 다른 프로그램이 녹음의 제목 · 전사 · 요약을 읽어 갈 수 있습니다. 조회 전용이며, 앱이 켜져 있는 동안만 응답합니다.
            </p>
          </div>
          <button className={status.enabled ? btnGhost : btn} disabled={busy} onClick={() => call("set_api", { enabled: !status.enabled, port })}>
            {status.enabled ? "끄기" : "켜기"}
          </button>
        </div>

        <p className="mt-3 flex items-center gap-2 text-sm">
          <span className={`inline-block h-2 w-2 rounded-full ${status.running ? "bg-green-500" : status.error ? "bg-red-500" : "bg-slate-300"}`} />
          {status.running ? <>실행 중 :: <code className="rounded bg-slate-100 px-1.5 py-0.5 text-xs">{base}</code></> : status.error ? "시작하지 못했습니다" : "꺼져 있습니다"}
        </p>
        {(status.error || error) && <p role="alert" className="mt-2 rounded border border-red-200 bg-red-50 px-3 py-2 text-sm text-red-700">{error || status.error}</p>}

        <div className="mt-4 grid grid-cols-[8rem_1fr] items-center gap-x-3 gap-y-3 text-sm">
          <label htmlFor="api-port" className="text-slate-600">포트</label>
          <div className="flex gap-2">
            <input id="api-port" className={input + " !w-32"} type="number" min={1024} max={65535} value={port} onChange={(e) => setPort(Math.floor(+e.target.value))} />
            {port !== status.port && (
              <button className={btn} disabled={busy} onClick={() => call("set_api", { enabled: status.enabled, port })}>적용</button>
            )}
          </div>

          {status.token && (
            <>
              <label htmlFor="api-token" className="text-slate-600">토큰</label>
              <div className="flex gap-2">
                <input id="api-token" className={input + " font-mono text-xs"} readOnly type={show ? "text" : "password"} value={status.token} />
                <button className={btnGhost} onClick={() => setShow(!show)}>{show ? "숨기기" : "보기"}</button>
                <Copy text={status.token} />
                <button
                  className={btnGhost + (renewing ? " !border-red-300 !bg-red-50 text-red-700" : "")}
                  disabled={busy}
                  onClick={() => (renewing ? (setRenewing(false), call("renew_api_token")) : setRenewing(true))}
                  onBlur={() => setRenewing(false)}
                >
                  {renewing ? "기존 토큰이 끊깁니다. 한 번 더" : "재발급"}
                </button>
              </div>
            </>
          )}
        </div>
        <p className="mt-3 text-xs text-slate-500">
          모든 요청에 <code>Authorization: Bearer 토큰</code> 헤더가 필요합니다. 토큰은 OS 키체인에 보관되며, 이 Mac 밖에서는 접속할 수 없습니다.
        </p>
      </section>

      <section className={card}>
        <h2 className="mb-3 text-sm font-semibold">사용 방법</h2>
        <div className="flex items-start gap-2">
          <pre className="min-w-0 flex-1 overflow-x-auto rounded bg-slate-900 p-3 font-mono text-xs text-slate-200">
            {show || !status.token ? curl : curl.replace(status.token, "••••••••")}
          </pre>
          <Copy text={curl} label="명령 복사" />
        </div>
        <table className="mt-3 w-full text-left text-sm">
          <tbody>
            {ENDPOINTS.map(([path, what]) => (
              <tr key={path} className="border-t border-slate-100">
                <td className="py-1.5 pr-4 font-mono text-xs whitespace-nowrap">{path}</td>
                <td className="py-1.5 text-slate-600">{what}</td>
              </tr>
            ))}
          </tbody>
        </table>
        <p className="mt-3 text-xs text-slate-500">
          <code>id</code>는 Drive 파일 ID라서 로컬 파일 이름이 바뀌어도 유지됩니다. 전사 · 요약이 아직 없으면 404(<code>not_ready</code>)를 돌려줍니다.
        </p>
      </section>
    </div>
  );
}
