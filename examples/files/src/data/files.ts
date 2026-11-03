// The official `files` provider, typed.

import { failure, type Failure } from "@tessela/kit/lib/failure";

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
  | { state: "failed"; failure: Failure }
  | { state: "ready"; path: string; entries: Entry[] };

const files = provider("files");

export const places = () => files.subscribe<{ title: string; icon: string; path: string }[]>("places")() ?? [];
export const recent = () => files.subscribe<string[]>("recent")() ?? [];

/** Asks once: a listing does not follow later changes in the folder. */
export const list = (path: string, done: (l: Listing) => void) =>
  files.call<{ path: string; entries: Entry[] }>("list", { path }, (r) => {
    done(r.ok ? { state: "ready", ...r.value! } : { state: "failed", failure: failure(r.error, "para esta pasta") });
  });

export const open = (path: string, failed: (f: Failure) => void) =>
  files.call("open", { path }, (r) => r.ok || failed(failure(r.error, "para abrir este arquivo")));
/** The system's file chooser: only what the user picks is granted. */
export const pick = (done: (path: string) => void, failed: (f: Failure) => void) =>
  files.call<string>("pick", { folder: true }, (r) => {
    if (!r.ok) failed(failure(r.error, "para esta pasta"));
    else if (r.value) done(r.value);
  });
