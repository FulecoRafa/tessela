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
  files.call<{ path: string; entries: Entry[] }>("list", { path }, (r) => {
    if (r.ok) done({ state: "ready", ...r.value! });
    else done(r.error!.startsWith("denied") ? { state: "denied" } : { state: "error", message: r.error! });
  });

export const open = (path: string, failed: (message: string) => void) =>
  files.call("open", { path }, (r) => r.ok || failed(r.error!));
/** The system's file chooser: only what the user picks is granted. */
export const pick = (done: (path: string) => void, failed: (message: string) => void) =>
  files.call<string>("pick", { folder: true }, (r) => {
    if (!r.ok) failed(r.error!);
    else if (r.value) done(r.value);
  });
