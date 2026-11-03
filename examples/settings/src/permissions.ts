// The broker, as Settings sees it.

export interface Request { id: number; app: string; provider: string; permission: string; title: string; scope: string }
export interface Grant { app: string; permission: string; scope: string; allow: boolean; at: number }
export interface TraceEntry { at: number; app: string; provider: string; method: string; permission: string; scope: string; decision: string }

const broker = provider("permissions");

export const pending = () => broker.subscribe<Request[]>("pending")() ?? [];
export const grants = () => broker.subscribe<Grant[]>("grants")() ?? [];
export const trace = () => broker.subscribe<TraceEntry[]>("trace")() ?? [];
export const decide = (id: number, decision: "once" | "always" | "deny") => broker.call("decide", { id, decision });
export const revoke = (g: Grant) => broker.call("revoke", { app: g.app, permission: g.permission, scope: g.scope });
