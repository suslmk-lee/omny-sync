export type Rule = {
  id: number;
  name: string;
  account_id: number;
  enabled: boolean;
  folder_id: string;
  local_path: string;
  keep_hierarchy: boolean;
  interval_minutes: number;
  transcribe: boolean;
  summarize: boolean;
  keep_deleted: boolean;
  filter: { extensions: string[]; max_size_mb: number; exclude: string[]; recent_days: number; export: "office" | "pdf" | "skip" };
};
export type Field = { key: string; label: string; secret: boolean };
export type Provider = {
  id: string;
  name: string;
  available: boolean;
  fields: Field[];
  setup_hint: string;
  location_label: string;
  location_hint: string;
  picker: "remote" | "local" | "none";
};
export type Account = { id: number; provider: string; label: string; connected: boolean; identity: string | null; configured: boolean; rules: number };
export type Overview = { syncing: boolean; engine_problem: string | null; providers: Provider[]; accounts: Account[]; rules: Rule[]; last_runs: Record<number, { at: number; ok: boolean; text: string }> };
export type Progress = { current: number; total: number; name: string };
export type Page = "library" | "sources" | "processing" | "export" | "settings";

/** Name to show for a rule: the user's, or the local folder's. */
export const ruleName = (r: Rule) => r.name.trim() || r.local_path.split("/").filter(Boolean).pop() || `규칙 ${r.id}`;
