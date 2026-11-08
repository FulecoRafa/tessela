// The broker, as Settings sees it.

export interface Request { id: number; app: string; provider: string; permission: string; title: string; scope: string }
export interface Grant { app: string; provider: string; permission: string; scope: string; shown_scope?: string; allow: boolean; at: number; installed: boolean }
/** A setting kept for an app that is not installed; `value` is as stored. */
export interface LeftBehind { space: string; key: string; value: string }
export interface TraceEntry { id: number; at: number; app: string; provider: string; method: string; permission: string; scope: string; decision: string; waited: number }

const broker = provider("permissions");

export const pending = () => broker.subscribe<Request[]>("pending")() ?? [];
export const grants = () => broker.subscribe<Grant[]>("grants")() ?? [];
export const leftBehind = () => broker.subscribe<LeftBehind[]>("leftBehind")() ?? [];
export const trace = () => broker.subscribe<TraceEntry[]>("trace")() ?? [];
/** What provider:secrets keeps, by name: the values stay in the system's vault. */
export interface Secret { owner: string; name: string; created: number; used: number | null; used_by: string | null; installed: boolean }
export const secrets = () => broker.subscribe<Secret[]>("secrets")() ?? [];
export const forgetSecret = (s: Secret) => broker.call("forgetSecret", { owner: s.owner, name: s.name });
/** Asked every time, with no answer kept (broker.rs, asked_each_time). */
export const eachTime = (r: { provider: string; permission: string }) => r.provider === "secrets" && r.permission === "secrets.elevate";
/** What the broker could not read or send: without it, an empty list looks like an answer. */
export interface Problems {
  /** The system's words, for the log. */
  permissions?: string | null;
  /** Which file it is about. */
  permissionsFile?: string | null;
  settings?: string | null;
  settingsFile?: string | null;
  truncated?: boolean;
  manifests?: { path: string; error: string }[] | null;
}
export const problems = () => broker.subscribe<Problems>("problems")() ?? {};
const titles = () => broker.subscribe<Record<string, Record<string, string>>>("titles")() ?? {};

// What a grant is about, in the words of who declares it. It may outlive that
// app's manifest, and then its id is all there is.
export function titleOf(g: { app: string; provider: string; permission: string }): string {
  const known = titles();
  return known[`${g.app}/${g.provider}`]?.[g.permission] ?? known[g.provider]?.[g.permission] ?? g.permission;
}

// Every decision the broker writes down (broker.rs). One not here shows as it is.
const DECISIONS: Record<string, string> = {
  "allowed": "permitido",
  "allowed once": "permitido uma vez",
  "allowed always": "permitido sempre",
  "trusted": "permitido: app de confiança",
  "picked": "escolhido por você",
  "denied": "negado",
  "denied by the user": "negado por você",
  "unanswered": "sem resposta",
  "asker gone": "o app saiu antes da resposta",
  "too long": "pedido longo demais",
  "malformed": "pedido malformado",
  "too many requests": "pedidos demais",
  "nothing to ask with": "não foi possível perguntar",
  "confined: its own only": "recusado: um app confinado só alcança os próprios segredos",
  "elevated": "executado como administrador",
};

// What the gate refused on its own, with its reason (gate.rs).
function refusal(decision: string): string | undefined {
  if (!decision.startsWith("denied:")) return undefined;
  if (decision.includes("declared")) return "recusado: fora do que o app declara";
  if (decision.includes("argument") || decision.includes("scope")) return "recusado: pedido sem um argumento válido";
  return undefined;
}

// How an elevation ended, after the system's own prompt (secrets.rs).
function elevation(decision: string): string | undefined {
  if (decision.startsWith("elevated, exit ")) return `executado como administrador, terminou com ${decision.slice(15)}`;
  if (decision.startsWith("not elevated: ")) return `não executado: ${decision.slice(14)}`;
  return undefined;
}

export const decisionText = (decision: string) => DECISIONS[decision] ?? refusal(decision) ?? elevation(decision) ?? decision;
export const decide = (id: number, decision: "once" | "always" | "deny") => broker.call("decide", { id, decision });
export const revoke = (g: Grant) => broker.call("revoke", { app: g.app, provider: g.provider, permission: g.permission, scope: g.scope });

export interface Field { key: string; title: string; type: "bool" | "number" | "text" | "choice"; options: string[]; labels?: Record<string, string>; default: unknown; value: unknown; layer: "default" | "system" | "user" }
export interface Tab { space: string; title: string; fields: Field[] }

export const tabs = () => broker.subscribe<Tab[]>("settings")() ?? [];
type Done = (r: { ok: boolean; error?: string }) => void;
export const setSetting = (space: string, key: string, value: unknown, done?: Done) =>
  broker.call("setSetting", { space, key, value }, done);
export const resetSetting = (space: string, key: string, done?: Done) => broker.call("resetSetting", { space, key }, done);
