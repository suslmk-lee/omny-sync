import { useEffect, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import Api from "./Api";
import { Alert, Confirm, Dot, Field, small } from "./bits";
import { Rule, ruleName } from "./types";
import { btn, btnGhost, card, input } from "./ui";

type Config = {
  rule_ids: number[];
  auto: boolean;
  include_transcript: boolean;
  tested: boolean;
  url: string;
  host: string;
  port: number;
  username: string;
  from: string;
  to: string[];
};
export type Destination = { id: number; kind: "slack" | "email" | "mate"; name: string; enabled: boolean; config: Config; has_secret: boolean };
type Delivery = {
  id: number;
  destination_id: number;
  status: string;
  attempts: number;
  last_error: string | null;
  updated_at: number;
  sent_at: number | null;
  note: string | null;
  destination: string;
  kind: string;
  title: string;
  filename: string;
};

const KIND = { slack: "Slack", email: "메일", mate: "Mate" };
const STATUS: Record<string, { label: string; tone: string }> = {
  pending: { label: "대기", tone: "bg-slate-200 text-slate-700" },
  sending: { label: "전송 중", tone: "bg-blue-100 text-blue-700" },
  sent: { label: "전송됨", tone: "bg-green-100 text-green-700" },
  failed: { label: "재시도 예정", tone: "bg-amber-100 text-amber-800" },
  stopped: { label: "실패", tone: "bg-red-100 text-red-700" },
  unknown: { label: "결과 불명", tone: "bg-amber-100 text-amber-800" },
  skipped: { label: "보내지 않음", tone: "bg-slate-100 text-slate-500" },
};
const when = (secs: number) => {
  const d = new Date(secs * 1000);
  return `${d.getMonth() + 1}/${d.getDate()} ${String(d.getHours()).padStart(2, "0")}:${String(d.getMinutes()).padStart(2, "0")}`;
};
const blank = (kind: Destination["kind"]): Destination => ({
  id: 0,
  kind,
  name: "",
  enabled: true,
  has_secret: false,
  config: { rule_ids: [], auto: false, include_transcript: false, tested: false, url: "", host: "", port: 587, username: "", from: "", to: [] },
});

function Editor({ initial, rules, onClose }: { initial: Destination; rules: Rule[]; onClose: (saved: boolean) => void }) {
  const [d, setD] = useState(initial);
  const [secret, setSecret] = useState("");
  const [to, setTo] = useState(initial.config.to.join(", "));
  const [error, setError] = useState("");
  const set = (patch: Partial<Config>) => setD({ ...d, config: { ...d.config, ...patch } });
  const toggleRule = (id: number) => set({ rule_ids: d.config.rule_ids.includes(id) ? d.config.rule_ids.filter((x) => x !== id) : [...d.config.rule_ids, id] });
  const save = (e: React.FormEvent) => {
    e.preventDefault();
    const destination = { ...d, config: { ...d.config, to: to.split(",").map((x) => x.trim()).filter(Boolean) } };
    invoke("save_destination", { destination, secret: secret || null }).then(() => onClose(true), (err) => setError(String(err)));
  };
  const kept = d.has_secret ? "저장된 값 유지 (바꿀 때만 입력)" : "";

  return (
    <form className={card + " space-y-4"} onSubmit={save}>
      <h2 className="text-sm font-semibold">{initial.id ? `${KIND[d.kind]} 전송 대상 편집` : `새 ${KIND[d.kind]} 전송 대상`}</h2>

      <fieldset className="space-y-3">
        <legend className="mb-2 text-xs font-semibold tracking-wide text-slate-500">보낼 곳</legend>
        <Field label="이름">
          <input className={input} value={d.name} placeholder={{ slack: "예: #회의록 채널", email: "예: 팀 메일", mate: "예: Mate" }[d.kind]} onChange={(e) => setD({ ...d, name: e.target.value })} />
        </Field>
        {d.kind === "mate" ? (
          <>
            <Field label="서버 주소">
              <input className={input} value={d.config.url} placeholder="https://…" onChange={(e) => set({ url: e.target.value })} />
            </Field>
            <Field label="개인 API 토큰">
              <input className={input} type="password" value={secret} placeholder={kept || "qmr_…"} onChange={(e) => setSecret(e.target.value)} />
            </Field>
            <p className="text-xs text-slate-500">
              Mate가 녹음 내용을 보고 맞는 프로젝트의 자료에 넣습니다. 제목 · 요약과 함께 <b>전사 전문</b>이 전송됩니다. 토큰은 OS 키체인에 보관됩니다.
            </p>
          </>
        ) : d.kind === "slack" ? (
          <>
            <Field label="Incoming Webhook 주소">
              <input className={input} type="password" value={secret} placeholder={kept || "https://hooks.slack.com/services/…"} onChange={(e) => setSecret(e.target.value)} />
            </Field>
            <p className="text-xs text-slate-500">
              Slack에서 앱을 만들어 Incoming Webhooks를 켜고, 보낼 채널을 골라 받은 주소입니다. 주소 하나가 채널 하나에 대응합니다. 주소는 OS 키체인에 보관됩니다.
            </p>
          </>
        ) : (
          <>
            <div className="grid grid-cols-[1fr_7rem] gap-3">
              <Field label="SMTP 서버">
                <input className={input} value={d.config.host} placeholder="smtp.gmail.com" onChange={(e) => set({ host: e.target.value })} />
              </Field>
              <Field label="포트">
                <input className={input} type="number" min={1} max={65535} value={d.config.port} onChange={(e) => set({ port: Math.floor(+e.target.value) })} />
              </Field>
            </div>
            <div className="grid grid-cols-2 gap-3">
              <Field label="계정 (아이디)">
                <input className={input} value={d.config.username} placeholder="me@example.com" onChange={(e) => set({ username: e.target.value })} />
              </Field>
              <Field label="비밀번호">
                <input className={input} type="password" value={secret} placeholder={kept} onChange={(e) => setSecret(e.target.value)} />
              </Field>
              <Field label="보내는 사람">
                <input className={input} value={d.config.from} placeholder="me@example.com" onChange={(e) => set({ from: e.target.value })} />
              </Field>
              <Field label="받는 사람 (쉼표 구분)">
                <input className={input} value={to} placeholder="team@example.com" onChange={(e) => setTo(e.target.value)} />
              </Field>
            </div>
            <p className="text-xs text-slate-500">
              포트 465는 TLS, 그 외(587 등)는 STARTTLS로 접속합니다. Gmail은 계정 비밀번호 대신 '앱 비밀번호'를 써야 합니다. 비밀번호는 OS 키체인에 보관됩니다.
            </p>
          </>
        )}
      </fieldset>

      <fieldset>
        <legend className="mb-2 text-xs font-semibold tracking-wide text-slate-500">무엇을 보낼지</legend>
        <p className="mb-2 text-sm text-slate-700">요약이 새로 만들어진 녹음의 {d.kind === "mate" ? "제목 · 요약 · 전사 전문" : "제목과 요약"}을 보냅니다. 대상 규칙:</p>
        <div className="flex flex-wrap gap-x-5 gap-y-2 text-sm">
          {rules.map((r) => (
            <label key={r.id} className="flex items-center gap-2">
              <input type="checkbox" checked={d.config.rule_ids.includes(r.id)} onChange={() => toggleRule(r.id)} />
              {ruleName(r)}
            </label>
          ))}
        </div>
        <p className="mt-1.5 text-xs text-slate-500">{d.config.rule_ids.length ? "고른 규칙의 녹음만 보냅니다." : "아무것도 고르지 않으면 모든 규칙의 녹음을 보냅니다."}</p>
        {d.kind !== "mate" && (
          <label className="mt-3 flex items-center gap-2 text-sm">
            <input type="checkbox" checked={d.config.include_transcript} onChange={(e) => set({ include_transcript: e.target.checked })} />
            전사문 전체도 함께 보내기 {d.kind === "email" ? "(첨부 파일)" : "(메시지 뒤에 붙임)"}
          </label>
        )}
      </fieldset>

      <fieldset>
        <legend className="mb-2 text-xs font-semibold tracking-wide text-slate-500">언제 보낼지</legend>
        <div className="space-y-2 text-sm">
          <label className="flex items-start gap-2">
            <input type="radio" className="mt-1" checked={!d.config.auto} onChange={() => set({ auto: false })} />
            <span>
              <b>확인 후 전송</b>
              <span className="block text-xs text-slate-500">요약이 만들어지면 승인 대기에 올리고, 내용을 보고 직접 보냅니다.</span>
            </span>
          </label>
          <label className={"flex items-start gap-2" + (d.config.tested ? "" : " opacity-60")}>
            <input type="radio" className="mt-1" disabled={!d.config.tested} checked={d.config.auto} onChange={() => set({ auto: true })} />
            <span>
              <b>자동 전송</b>
              <span className="block text-xs text-slate-500">
                {d.config.tested ? "요약이 만들어지면 바로 보냅니다. 보낸 것은 되돌릴 수 없습니다." : `${d.kind === "mate" ? "연결 확인" : "시험 전송"}이 성공한 뒤에 고를 수 있습니다. 먼저 저장하고 목록에서 눌러 주세요.`}
              </span>
            </span>
          </label>
        </div>
      </fieldset>

      <Alert>{error}</Alert>
      <div className="flex justify-end gap-2">
        <button type="button" className={btnGhost} onClick={() => onClose(false)}>취소</button>
        <button className={btn}>저장</button>
      </div>
    </form>
  );
}

/** Sending results elsewhere: destinations, what is waiting for approval, and what was sent. */
export default function Export({ rules }: { rules: Rule[] }) {
  const [destinations, setDestinations] = useState<Destination[]>([]);
  const [deliveries, setDeliveries] = useState<Delivery[]>([]);
  const [editing, setEditing] = useState<Destination | null>(null);
  const [adding, setAdding] = useState(false);
  const [busy, setBusy] = useState(""); // what is being sent right now
  const [preview, setPreview] = useState<{ id: number; text: string } | null>(null);
  const [notice, setNotice] = useState<{ ok: boolean; text: string } | null>(null);

  const load = () => {
    invoke<Destination[]>("list_destinations").then(setDestinations);
    invoke<Delivery[]>("list_deliveries").then(setDeliveries);
  };
  useEffect(() => {
    load();
    const sub = listen("deliveries-changed", load);
    return () => void sub.then((off) => off());
  }, []);

  const run = (key: string, ok: string, cmd: string, args: Record<string, unknown>) => {
    setBusy(key);
    setNotice(null);
    return invoke(cmd, args)
      .then(() => ok && setNotice({ ok: true, text: ok }), (e) => setNotice({ ok: false, text: String(e) }))
      .finally(() => (setBusy(""), load()));
  };
  const showPreview = (id: number) =>
    preview?.id === id ? setPreview(null) : invoke<string>("preview_delivery", { id }).then((text) => setPreview({ id, text }), (e) => setNotice({ ok: false, text: String(e) }));

  if (editing) {
    return <Editor initial={editing} rules={rules} onClose={(saved) => (setEditing(null), saved && load())} />;
  }

  const waiting = deliveries.filter((d) => d.status === "pending");
  const history = deliveries.filter((d) => d.status !== "pending");
  return (
    <>
      {notice && (
        <p role="status" className={`rounded border px-3 py-2 text-sm ${notice.ok ? "border-green-200 bg-green-50 text-green-800" : "border-red-200 bg-red-50 text-red-700"}`}>{notice.text}</p>
      )}

      <section className={card}>
        <div className="mb-3 flex items-center justify-between">
          <div>
            <h2 className="text-sm font-semibold">전송 대상</h2>
            <p className="mt-0.5 text-xs text-slate-500">요약이 만들어지면 제목과 요약을 보낼 곳입니다. 같은 녹음을 같은 곳에 두 번 자동으로 보내지 않습니다.</p>
          </div>
          <button className={btn} onClick={() => setAdding(!adding)}>{adding ? "닫기" : "대상 추가"}</button>
        </div>

        {adding && (
          <div className="mb-3 grid grid-cols-3 gap-2 rounded-md bg-slate-50 p-3">
            {(["slack", "email", "mate"] as const).map((kind) => (
              <button key={kind} className="rounded-md border border-slate-200 bg-white px-3 py-2 text-left text-sm hover:border-blue-400" onClick={() => (setAdding(false), setEditing(blank(kind)))}>
                <span className="block font-medium">{KIND[kind]}</span>
                <span className="text-xs text-slate-500">{{ slack: "채널의 Incoming Webhook으로 보내기", email: "SMTP 서버로 메일 보내기", mate: "Mate 서버가 프로젝트 자료에 넣기" }[kind]}</span>
              </button>
            ))}
          </div>
        )}

        {destinations.length === 0 && !adding && <p className="rounded-md bg-slate-50 p-4 text-sm text-slate-600">아직 전송 대상이 없습니다. '대상 추가'로 Slack 채널이나 메일을 연결하세요.</p>}
        <ul className="divide-y divide-slate-100">
          {destinations.map((d) => (
            <li key={d.id} className={"flex items-center gap-3 py-3 first:pt-0 last:pb-0" + (d.enabled ? "" : " opacity-60")}>
              <input
                type="checkbox"
                aria-label={`${d.name} 사용`}
                title={d.enabled ? "사용 중" : "꺼짐 (보내지 않습니다)"}
                checked={d.enabled}
                onChange={(e) => run("", "", "save_destination", { destination: { ...d, enabled: e.target.checked }, secret: null })}
              />
              <div className="min-w-0 flex-1">
                <p className="truncate text-sm font-medium">{d.name}</p>
                <p className="truncate text-xs text-slate-500">
                  {KIND[d.kind]}
                  {d.kind === "email" && ` → ${d.config.to.join(", ")}`} · {d.config.auto ? "자동 전송" : "확인 후 전송"} ·{" "}
                  {d.config.rule_ids.length ? rules.filter((r) => d.config.rule_ids.includes(r.id)).map(ruleName).join(", ") : "모든 규칙"}
                  {(d.config.include_transcript || d.kind === "mate") && " · 전사문 포함"}
                </p>
              </div>
              {!d.config.tested && <span className="shrink-0 rounded bg-amber-100 px-1.5 py-0.5 text-[10px] font-medium text-amber-800">{d.kind === "mate" ? "연결 확인 전" : "시험 전송 전"}</span>}
              <button className={small} disabled={!!busy} onClick={() => run(`test${d.id}`, d.kind === "mate" ? `'${d.name}' 서버와 토큰을 확인했습니다. 실제 녹음은 보내지 않았습니다.` : `'${d.name}'(으)로 시험 메시지를 보냈습니다. 받은 쪽에서 확인해 보세요.`, "test_destination", { id: d.id })}>
                {busy === `test${d.id}` ? "확인 중…" : d.kind === "mate" ? "연결 확인" : "시험 전송"}
              </button>
              <button className={small} onClick={() => setEditing(d)}>편집</button>
              <Confirm label="삭제" armedLabel="한 번 더 누르면 삭제" onConfirm={() => run("", "", "delete_destination", { id: d.id })} />
            </li>
          ))}
        </ul>
      </section>

      {waiting.length > 0 && (
        <section className={card + " !border-blue-200"}>
          <h2 className="text-sm font-semibold">승인 대기 {waiting.length}건</h2>
          <p className="mt-0.5 mb-3 text-xs text-slate-500">내용을 확인하고 보낼지 정하세요. 보내기 전에는 아무것도 나가지 않습니다.</p>
          <ul className="divide-y divide-slate-100">
            {waiting.map((d) => (
              <li key={d.id} className="py-3 first:pt-0 last:pb-0">
                <div className="flex items-center gap-3">
                  <div className="min-w-0 flex-1">
                    <p className="truncate text-sm font-medium">{d.title}</p>
                    <p className="truncate text-xs text-slate-500">{d.filename} → {d.destination}</p>
                  </div>
                  <button className={small} onClick={() => showPreview(d.id)}>{preview?.id === d.id ? "미리보기 닫기" : "미리보기"}</button>
                  <button className={small} disabled={!!busy} onClick={() => run("", "", "skip_delivery", { id: d.id })}>보내지 않음</button>
                  <button className={btn + " !h-7 !px-2.5 !text-xs"} disabled={!!busy} onClick={() => run(`send${d.id}`, `'${d.title}'을(를) ${d.destination}(으)로 보냈습니다.`, "send_delivery", { id: d.id })}>
                    {busy === `send${d.id}` ? "보내는 중…" : "보내기"}
                  </button>
                </div>
                {preview?.id === d.id && <pre className="mt-2 max-h-56 overflow-y-auto whitespace-pre-wrap rounded bg-slate-50 p-3 text-xs text-slate-700">{preview.text}</pre>}
              </li>
            ))}
          </ul>
        </section>
      )}

      {history.length > 0 && (
        <section className={card}>
          <h2 className="mb-3 text-sm font-semibold">전송 기록</h2>
          <ul className="divide-y divide-slate-100">
            {history.map((d) => {
              const s = STATUS[d.status] ?? { label: d.status, tone: "bg-slate-100 text-slate-600" };
              return (
                <li key={d.id} className="flex items-center gap-3 py-2 first:pt-0 last:pb-0">
                  <span className={`w-16 shrink-0 whitespace-nowrap rounded px-1.5 text-center py-0.5 text-[10px] font-medium ${s.tone}`}>{s.label}</span>
                  <div className="min-w-0 flex-1">
                    <p className="truncate text-sm">{d.title} <span className="text-slate-400">→</span> {d.destination}</p>
                    <p className="truncate text-xs text-slate-500" title={d.last_error ?? d.note ?? ""}>
                      {when(d.sent_at ?? d.updated_at)}
                      {d.last_error ? ` · ${d.last_error}` : d.note && d.status === "sent" ? ` · ${d.note}` : ""}
                    </p>
                  </div>
                  {d.status !== "sending" && (
                    <Confirm
                      label={d.status === "sent" ? "다시 보내기" : "보내기"}
                      armedLabel={d.status === "sent" || d.status === "unknown" ? "중복될 수 있습니다. 한 번 더" : "한 번 더 누르면 전송"}
                      disabled={!!busy}
                      onConfirm={() => run(`send${d.id}`, `'${d.title}'을(를) ${d.destination}(으)로 보냈습니다.`, "send_delivery", { id: d.id })}
                    />
                  )}
                </li>
              );
            })}
          </ul>
        </section>
      )}

      <div className="flex items-center gap-2 pt-2 text-xs font-semibold tracking-wide text-slate-500">
        <Dot state="off" /> 다른 프로그램이 읽어 가기
      </div>
      <Api />
    </>
  );
}
