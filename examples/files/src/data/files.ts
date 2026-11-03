// The official `files` provider, typed.

export interface Entry {
  name: string;
  path: string;
  dir: boolean;
  size: number;
  /** Epoch milliseconds. */
  modified: number;
}

export type Listing =
  | { state: "loading" }
  | { state: "denied" }
  | { state: "error"; message: string }
  | { state: "ready"; path: string; entries: Entry[] };

const files = provider("files");

export const places = () => files.subscribe<{ title: string; icon: string; path: string }[]>("places")() ?? [];
export const recent = () => files.subscribe<string[]>("recent")() ?? [];

/** Asks once: a listing does not follow later changes in the folder. */
export const list = (path: string, done: (l: Listing) => void) =>
  files.call<Listing>("list", { path }, (r) => done(r.ok ? r.value! : { state: "error", message: r.error! }));

export const open = (path: string) => files.call("open", { path });
/** The system's file chooser: only what the user picks is granted. */
export const pick = (done: (path: string) => void) =>
  files.call<string>("pick", { folder: true }, (r) => r.ok && r.value && done(r.value));
