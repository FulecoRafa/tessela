// Every system provider has a `status` topic, read without a permission: it
// says why the guarded one is empty (no backend here, another program owns
// the name, the system turned it off). With a backend, an empty one is a
// permission this app does not have.

export interface Status {
  state: "starting" | "ok" | "unsupported" | "unavailable" | "taken" | "denied";
  detail: unknown;
}

const SAID: Record<string, string> = {
  starting: "começando…",
  unsupported: "este sistema não tem",
  unavailable: "o sistema não respondeu",
  taken: "outro programa já cuida disto",
  denied: "o sistema desligou",
};

const detail = (s: Status) => {
  const d = s.detail as { owner?: { executable?: string } } | string | null;
  if (typeof d === "string") return d;
  return d?.owner?.executable ?? "";
};

/**
 * `body()` once the provider has a backend and `value` came; a line that says
 * why otherwise. A read that waits on the person and one refused look the same
 * here (no value), so the line says what is true of both.
 */
export function Guarded<T>(p: { provider: ServiceHandle; path: string; body: (value: T) => ViewNode }) {
  const status = p.provider.subscribe<Status>("status");
  const value = p.provider.subscribe<T>(p.path);
  return () => {
    const s = status();
    const v = value();
    if (s && s.state !== "ok") {
      return (
        <Box direction="column" gap={2}>
          <Label text={SAID[s.state] ?? s.state} size={12} color="$textMuted" />
          {detail(s) ? <Label text={detail(s)} size={11} color="$textFaint" wrap lines={3} /> : null}
        </Box>
      );
    }
    if (v === undefined || v === null) return <Label text="precisa da sua permissão" size={12} color="$textMuted" />;
    return p.body(v);
  };
}
