import { useEffect, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { open } from "@tauri-apps/plugin-dialog";
import { Alert, Confirm, Dot, Field, small } from "./bits";
import { Account, Overview, Provider, Rule, ruleName } from "./types";
import { btn, btnGhost, card, input } from "./ui";

const when = (secs: number) => {
  const d = new Date(secs * 1000);
  const time = `${String(d.getHours()).padStart(2, "0")}:${String(d.getMinutes()).padStart(2, "0")}`;
  return d.toDateString() === new Date().toDateString() ? time : `${d.getMonth() + 1}/${d.getDate()} ${time}`;
};
const toList = (s: string) => s.split(",").map((x) => x.trim()).filter(Boolean);

const newRule = (accountId: number): Rule => ({
  id: 0,
  name: "",
  account_id: accountId,
  enabled: true,
  folder_id: "",
  local_path: "",
  keep_hierarchy: true,
  interval_minutes: 0,
  transcribe: false,
  summarize: false,
  keep_deleted: false,
  filter: { extensions: [], max_size_mb: 0, exclude: [], recent_days: 0, export: "office" },
});

/** Connection form for one account: the provider's own fields, then its sign-in. */
function Connect({ account, provider, onDone }: { account: Account; provider: Provider; onDone: () => void }) {
  const [fields, setFields] = useState<Record<string, string>>({});
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const submit = (e: React.FormEvent) => {
    e.preventDefault();
    setBusy(true);
    invoke("connect_account", { id: account.id, fields })
      .then(() => (setError(""), onDone()), (err) => setError(String(err)))
      .finally(() => setBusy(false));
  };
  return (
    <form className="mt-3 space-y-3 border-t border-slate-100 pt-3" onSubmit={submit}>
      {provider.setup_hint && <p className="text-xs text-slate-500">{provider.setup_hint}</p>}
      <div className="grid grid-cols-2 gap-3">
        {provider.fields.map((f) => (
          <Field key={f.key} label={f.label}>
            <input className={input} type={f.secret ? "password" : "text"} value={fields[f.key] ?? ""} onChange={(e) => setFields({ ...fields, [f.key]: e.target.value })} />
          </Field>
        ))}
      </div>
      <Alert>{error}</Alert>
      <button className={btn} disabled={busy}>{busy ? "브라우저에서 로그인 대기 중…" : `${provider.name}에 로그인`}</button>
    </form>
  );
}

type Folder = { id: string; name: string };

/** Step through the account's folders and pick one, instead of pasting an ID. */
function FolderBrowser({ accountId, onPick }: { accountId: number; onPick: (folder: Folder) => void }) {
  const [trail, setTrail] = useState<Folder[]>([]); // from the top level down to where we are
  const [folders, setFolders] = useState<Folder[] | null>(null);
  const [error, setError] = useState("");
  const here = trail[trail.length - 1];

  useEffect(() => {
    let stale = false;
    setFolders(null);
    invoke<Folder[]>("list_remote_folders", { accountId, parent: here?.id ?? null }).then(
      (f) => !stale && (setFolders(f), setError("")),
      (e) => !stale && (setFolders([]), setError(String(e))),
    );
    return () => void (stale = true);
  }, [accountId, here?.id]);

  return (
    <div className="col-span-2 rounded-md border border-slate-200 bg-slate-50 p-3">
      <div className="mb-2 flex items-center gap-2 text-xs">
        <button type="button" className={small} disabled={!trail.length} onClick={() => setTrail(trail.slice(0, -1))}>상위로</button>
        <span className="min-w-0 flex-1 truncate text-slate-600">최상위{trail.map((f) => ` / ${f.name}`).join("")}</span>
        {here && <button type="button" className={btn + " !h-7 !px-2.5 !text-xs"} onClick={() => onPick(here)}>'{here.name}' 선택</button>}
      </div>
      <Alert>{error}</Alert>
      <ul className="max-h-44 overflow-y-auto rounded border border-slate-200 bg-white">
        {!folders && <li className="px-3 py-2 text-sm text-slate-500">불러오는 중…</li>}
        {folders?.length === 0 && !error && <li className="px-3 py-2 text-sm text-slate-500">하위 폴더가 없습니다.</li>}
        {folders?.map((f) => (
          <li key={f.id}>
            <button type="button" className="block w-full truncate border-b border-slate-100 px-3 py-1.5 text-left text-sm hover:bg-slate-50" onClick={() => setTrail([...trail, f])}>
              {f.name}
            </button>
          </li>
        ))}
      </ul>
    </div>
  );
}

function RuleEditor({ initial, overview, onClose }: { initial: Rule; overview: Overview; onClose: (saved: boolean) => void }) {
  const [rule, setRule] = useState(initial);
  const [error, setError] = useState("");
  const [browsing, setBrowsing] = useState(false);
  const [picked, setPicked] = useState(""); // name of the folder chosen in the browser
  const account = overview.accounts.find((a) => a.id === rule.account_id);
  const provider = overview.providers.find((p) => p.id === account?.provider);
  const filter = (patch: Partial<Rule["filter"]>) => setRule({ ...rule, filter: { ...rule.filter, ...patch } });
  const number = (v: string) => Math.max(0, Math.floor(+v));
  const pickFolder = async () => {
    const dir = await open({ directory: true });
    if (dir) setRule({ ...rule, local_path: dir });
  };
  const pickSource = async () => {
    const dir = await open({ directory: true });
    if (dir) setRule({ ...rule, folder_id: dir });
  };
  const save = (e: React.FormEvent) => {
    e.preventDefault();
    invoke("save_rule", { rule }).then(() => onClose(true), (err) => setError(String(err)));
  };

  return (
    <form className={card + " space-y-4"} onSubmit={save}>
      <h2 className="text-sm font-semibold">{initial.id ? "동기화 규칙 편집" : "새 동기화 규칙"}</h2>

      <fieldset className="space-y-3">
        <legend className="mb-2 text-xs font-semibold tracking-wide text-slate-500">가져올 곳</legend>
        <div className="grid grid-cols-2 gap-3">
          <Field label="규칙 이름 (비우면 폴더 이름)">
            <input className={input} value={rule.name} placeholder="예: 회의 녹음" onChange={(e) => setRule({ ...rule, name: e.target.value })} />
          </Field>
          <Field label="저장소 계정">
            <select className={input + " select"} value={rule.account_id} onChange={(e) => (setRule({ ...rule, account_id: +e.target.value, folder_id: "" }), setBrowsing(false), setPicked(""))}>
              {overview.accounts.map((a) => (
                <option key={a.id} value={a.id}>{overview.providers.find((p) => p.id === a.provider)?.name ?? a.label}{a.identity ? ` · ${a.identity}` : ""}</option>
              ))}
            </select>
          </Field>
          <Field label={(provider?.location_label ?? "원격 폴더") + (picked ? ` :: ${picked}` : "")}>
            <div className="flex gap-2">
              <input className={input} value={rule.folder_id} placeholder={provider?.location_hint} onChange={(e) => (setRule({ ...rule, folder_id: e.target.value }), setPicked(""))} />
              {provider?.picker === "local" && <button type="button" className={btnGhost} onClick={pickSource}>선택</button>}
              {provider?.picker === "remote" && (
                <button type="button" className={btnGhost} disabled={!account?.connected} onClick={() => setBrowsing(!browsing)}>{browsing ? "닫기" : "찾아보기"}</button>
              )}
            </div>
          </Field>
          <Field label="로컬 저장 경로">
            <div className="flex gap-2">
              <input className={input} value={rule.local_path} onChange={(e) => setRule({ ...rule, local_path: e.target.value })} />
              <button type="button" className={btnGhost} onClick={pickFolder}>선택</button>
            </div>
          </Field>
          {browsing && account && <FolderBrowser accountId={account.id} onPick={(f) => (setRule({ ...rule, folder_id: f.id }), setPicked(f.name), setBrowsing(false))} />}
        </div>
      </fieldset>

      <fieldset className="space-y-3">
        <legend className="mb-2 text-xs font-semibold tracking-wide text-slate-500">조건과 주기</legend>
        <div className="grid grid-cols-2 gap-3">
          <Field label="확장자 (쉼표 구분, 비우면 전체)">
            <input className={input} placeholder="mp3, wav, pdf" defaultValue={rule.filter.extensions.join(", ")} onChange={(e) => filter({ extensions: toList(e.target.value) })} />
          </Field>
          <Field label="제외 (경로에 포함된 문자열, 쉼표 구분)">
            <input className={input} placeholder="임시, backup" defaultValue={rule.filter.exclude.join(", ")} onChange={(e) => filter({ exclude: toList(e.target.value) })} />
          </Field>
        </div>
        <div className="grid grid-cols-3 gap-3">
          <Field label="최대 크기 (MB)">
            <input className={input} type="number" min={0} value={rule.filter.max_size_mb} onChange={(e) => filter({ max_size_mb: number(e.target.value) })} />
          </Field>
          <Field label="최근 N일만">
            <input className={input} type="number" min={0} value={rule.filter.recent_days} onChange={(e) => filter({ recent_days: number(e.target.value) })} />
          </Field>
          <Field label="자동 동기화 주기 (분)">
            <input className={input} type="number" min={0} value={rule.interval_minutes} onChange={(e) => setRule({ ...rule, interval_minutes: number(e.target.value) })} />
          </Field>
        </div>
        <p className="text-xs text-slate-500">0 = 크기 제한 없음 · 전체 기간 · 수동 동기화. 최근 N일은 저장소에 추가되거나 수정된 날 기준입니다.</p>
        <div className="flex items-center gap-5 text-sm">
          <label className="flex items-center gap-2">
            <input type="checkbox" checked={rule.keep_hierarchy} onChange={(e) => setRule({ ...rule, keep_hierarchy: e.target.checked })} />
            하위 폴더 구조 유지
          </label>
          <label className="flex items-center gap-2" title="꺼 두면, 로컬에서 지운 파일을 다음 동기화 때 다시 받습니다. 원격에서 파일이 바뀌면 어느 쪽이든 새로 받습니다.">
            <input type="checkbox" checked={rule.keep_deleted} onChange={(e) => setRule({ ...rule, keep_deleted: e.target.checked })} />
            로컬에서 지운 파일은 다시 받지 않기
          </label>
        </div>
      </fieldset>

      {provider?.id === "gdrive" && (
        <fieldset>
          <legend className="mb-2 text-xs font-semibold tracking-wide text-slate-500">Google Drive 옵션</legend>
          <div className="w-1/3 pr-2">
            <Field label="Google 문서 · 시트 · 슬라이드">
              <select className={input + " select"} value={rule.filter.export} onChange={(e) => filter({ export: e.target.value as Rule["filter"]["export"] })}>
                <option value="office">Office 형식으로 받기</option>
                <option value="pdf">PDF로 받기</option>
                <option value="skip">건너뛰기</option>
              </select>
            </Field>
          </div>
        </fieldset>
      )}

      <fieldset>
        <legend className="mb-2 text-xs font-semibold tracking-wide text-slate-500">처리</legend>
        <div className="flex items-center gap-5 text-sm">
          <label className="flex items-center gap-2">
            <input type="checkbox" checked={rule.transcribe} onChange={(e) => setRule({ ...rule, transcribe: e.target.checked })} />
            음성 자동 전사 · 제목 생성
          </label>
          <label className={"flex items-center gap-2" + (rule.transcribe ? "" : " opacity-50")}>
            <input type="checkbox" disabled={!rule.transcribe} checked={rule.transcribe && rule.summarize} onChange={(e) => setRule({ ...rule, summarize: e.target.checked })} />
            요약 생성
          </label>
        </div>
        <p className="mt-1.5 text-xs text-slate-500">녹음이 Google NotebookLM으로 전송되어 처리됩니다. 엔진 상태와 요약 지시문은 '처리' 메뉴에서 관리합니다.</p>
      </fieldset>

      <Alert>{error}</Alert>
      <div className="flex justify-end gap-2">
        <button type="button" className={btnGhost} onClick={() => onClose(false)}>취소</button>
        <button className={btn}>저장</button>
      </div>
    </form>
  );
}

/** Where files come from: storage accounts, and the rules that pull folders from them. */
export default function Sources({ overview, syncing, refresh, onSync }: { overview: Overview; syncing: boolean; refresh: () => void; onSync: (ruleId: number) => void }) {
  const [editing, setEditing] = useState<Rule | null>(null);
  const [connecting, setConnecting] = useState<number | null>(null);
  const [adding, setAdding] = useState(false);
  const [error, setError] = useState("");

  const call = (cmd: string, args: Record<string, unknown>) => invoke(cmd, args).then(() => setError(""), (e) => setError(String(e))).then(refresh);
  const provider = (a: Account) => overview.providers.find((p) => p.id === a.provider);
  const addAccount = async (p: Provider) => {
    try {
      const id = await invoke<number>("add_account", { provider: p.id });
      setAdding(false);
      // Providers with nothing to enter (a local folder) are ready as soon as they are added.
      setConnecting(p.fields.length ? id : null);
      setError("");
    } catch (e) {
      setError(String(e));
    }
    refresh();
  };

  if (editing) {
    return <RuleEditor initial={editing} overview={overview} onClose={(saved) => (setEditing(null), saved && refresh())} />;
  }

  const usable = overview.accounts.find((a) => a.connected) ?? overview.accounts[0];
  return (
    <>
      <Alert>{error}</Alert>

      <section className={card}>
        <div className="mb-3 flex items-center justify-between">
          <div>
            <h2 className="text-sm font-semibold">저장소 계정</h2>
            <p className="mt-0.5 text-xs text-slate-500">파일을 가져올 클라우드 저장소입니다. 로그인 정보는 OS 키체인에만 보관됩니다.</p>
          </div>
          <button className={btnGhost} onClick={() => setAdding(!adding)}>{adding ? "닫기" : "계정 추가"}</button>
        </div>

        {adding && (
          <div className="mb-3 grid grid-cols-4 gap-2 rounded-md bg-slate-50 p-3">
            {overview.providers.map((p) => (
              <button
                key={p.id}
                disabled={!p.available}
                className="rounded-md border border-slate-200 bg-white px-3 py-2 text-left text-sm hover:border-blue-400 disabled:opacity-60 disabled:hover:border-slate-200"
                onClick={() => addAccount(p)}
              >
                <span className="block font-medium">{p.name}</span>
                <span className="text-xs text-slate-500">{p.available ? "연결하기" : "준비 중"}</span>
              </button>
            ))}
          </div>
        )}

        {overview.accounts.length === 0 && !adding && (
          <p className="rounded-md bg-slate-50 p-4 text-sm text-slate-600">연결된 계정이 없습니다. '계정 추가'로 저장소를 연결하세요.</p>
        )}
        <ul className="divide-y divide-slate-100">
          {overview.accounts.map((a) => {
            const p = provider(a);
            return (
              <li key={a.id} className="py-3 first:pt-0 last:pb-0">
                <div className="flex items-center gap-3">
                  <Dot state={a.connected ? "ok" : "off"} />
                  <div className="min-w-0 flex-1">
                    <p className="truncate text-sm font-medium">{p?.name ?? a.label}</p>
                    <p className="truncate text-xs text-slate-500">
                      {!p?.fields.length ? "로그인 없이 사용" : a.connected ? a.identity ?? "연결됨" : "연결되지 않음"} · 규칙 {a.rules}개
                    </p>
                  </div>
                  {!p?.fields.length ? null : a.connected ? (
                    <Confirm label="연결 해제" armedLabel="한 번 더 누르면 해제" disabled={syncing} onConfirm={() => call("disconnect_account", { id: a.id })} />
                  ) : (
                    <button className={small} onClick={() => setConnecting(connecting === a.id ? null : a.id)}>{connecting === a.id ? "닫기" : "연결"}</button>
                  )}
                  {a.rules === 0 && <Confirm label="삭제" armedLabel="한 번 더 누르면 삭제" onConfirm={() => call("delete_account", { id: a.id })} />}
                </div>
                {connecting === a.id && !a.connected && p && <Connect account={a} provider={p} onDone={() => (setConnecting(null), refresh())} />}
              </li>
            );
          })}
        </ul>
      </section>

      <section className={card}>
        <div className="mb-3 flex items-center justify-between">
          <div>
            <h2 className="text-sm font-semibold">동기화 규칙</h2>
            <p className="mt-0.5 text-xs text-slate-500">어느 폴더를 어디로, 어떤 조건으로 가져올지 정합니다. 받은 파일은 원격에서 지워져도 로컬에 남습니다.</p>
          </div>
          <button className={btn} disabled={!usable} title={usable ? "" : "계정을 먼저 추가하세요"} onClick={() => usable && setEditing(newRule(usable.id))}>
            규칙 추가
          </button>
        </div>

        {overview.rules.length === 0 && (
          <p className="rounded-md bg-slate-50 p-4 text-sm text-slate-600">
            {usable ? "아직 규칙이 없습니다. '규칙 추가'로 가져올 폴더를 지정하세요." : "계정을 연결한 뒤 규칙을 추가할 수 있습니다."}
          </p>
        )}
        <ul className="divide-y divide-slate-100">
          {overview.rules.map((r) => {
            const a = overview.accounts.find((x) => x.id === r.account_id);
            const p = a && provider(a);
            const tags = [
              r.interval_minutes ? `${r.interval_minutes}분마다` : "수동",
              r.filter.recent_days ? `최근 ${r.filter.recent_days}일` : "",
              r.filter.extensions.length ? r.filter.extensions.join(", ") : "",
              r.transcribe ? (r.summarize ? "전사 · 요약" : "전사") : "",
            ].filter(Boolean);
            const last = overview.last_runs[r.id];
            return (
              <li key={r.id} className={"flex items-center gap-3 py-3 first:pt-0 last:pb-0" + (r.enabled ? "" : " opacity-60")}>
                <input
                  type="checkbox"
                  aria-label={`${ruleName(r)} 사용`}
                  title={r.enabled ? "사용 중 (끄면 자동 · 전체 동기화에서 빠집니다)" : "꺼짐"}
                  checked={r.enabled}
                  onChange={(e) => call("save_rule", { rule: { ...r, enabled: e.target.checked } })}
                />
                <div className="min-w-0 flex-1">
                  <p className="truncate text-sm font-medium">{ruleName(r)}</p>
                  <p className="truncate text-xs text-slate-500" title={r.local_path}>
                    {p?.name ?? "계정 없음"}{a?.identity ? ` (${a.identity})` : ""} → {r.local_path}
                  </p>
                  <p className="mt-0.5 truncate text-xs text-slate-500">{tags.join(" · ")}</p>
                  {last && (
                    <p className={"mt-0.5 truncate text-xs " + (last.ok ? "text-slate-500" : "text-red-600")} title={last.text}>
                      마지막 동기화 {when(last.at)} · {last.text}
                    </p>
                  )}
                </div>
                <button className={small} disabled={syncing || !a?.connected} title={a?.connected ? "" : "계정이 연결되지 않았습니다"} onClick={() => onSync(r.id)}>동기화</button>
                <button className={small} onClick={() => setEditing(r)}>편집</button>
                <Confirm label="삭제" armedLabel="한 번 더 누르면 삭제 (파일은 유지)" disabled={syncing} onConfirm={() => call("delete_rule", { id: r.id })} />
              </li>
            );
          })}
        </ul>
      </section>
    </>
  );
}
