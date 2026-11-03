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
/** What the broker could not read or send: without it, an empty list looks like an answer. */
export interface Problems { permissions?: string | null; settings?: string | null; truncated?: boolean }
export const problems = () => broker.subscribe<Problems>("problems")() ?? {};
export const decide = (id: number, decision: "once" | "always" | "deny") => broker.call("decide", { id, decision });
export const revoke = (g: Grant) => broker.call("revoke", { app: g.app, provider: g.provider, permission: g.permission, scope: g.scope });

export interface Field { key: string; title: string; type: "bool" | "number" | "text" | "choice"; options: string[]; default: unknown; value: unknown; layer: "default" | "system" | "user" }
export interface Tab { space: string; title: string; fields: Field[] }

export const tabs = () => broker.subscribe<Tab[]>("settings")() ?? [];
export const setSetting = (space: string, key: string, value: unknown, done?: (r: { ok: boolean; error?: string }) => void) =>
  broker.call("setSetting", { space, key, value }, done);
export const resetSetting = (space: string, key: string) => broker.call("resetSetting", { space, key });
