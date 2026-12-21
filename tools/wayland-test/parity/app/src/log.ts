import { ONLY } from "./only";

/** Whether front `s` ("A".."F") is in this run. */
export const shows = (s: string) => ONLY === "all" || ONLY.split(/[ ,]+/).includes(s);

/**
 * The events of one surface, as a line a Label shows and the harness reads
 * through devtools: "<surface>#<count> <last entries, oldest first>".
 * An entry is "<node key>.<event>" plus the payload when there is one.
 */
export function eventLog(surface: string) {
  const entries = signal<string[]>([]);
  const count = signal(0);
  const push = (line: string) => {
    count.update((n) => n + 1);
    entries.update((e) => [...e, line].slice(-12));
  };
  const fmt = (e: any) => {
    if (e === null || e === undefined) return "";
    if (typeof e !== "object") return `:${e}`;
    if ("value" in e && typeof e.value === "number") return `=${Math.round(e.value * 100) / 100}`;
    return JSON.stringify(e);
  };
  /** A handler that logs `<key>.<event>` with its payload. */
  const on = (key: string, event: string) => (e?: any) => push(`${key}.${event}${fmt(e)}`);
  /** Every pointer handler of a Pill/Button/Box, logged. */
  const pointer = (key: string) => ({
    onClick: on(key, "click"),
    onPress: on(key, "press"),
    onRelease: on(key, "release"),
    onScroll: on(key, "scroll"),
  });
  const text = () => `${surface}#${count()} ${entries().join(" | ")}`;
  return { push, on, pointer, text, count };
}

export type Log = ReturnType<typeof eventLog>;
