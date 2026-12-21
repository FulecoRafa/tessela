// What the sidecar templates share (docs/adr/0035): `provider:source` reads
// the app's badge, a bus property, a file or a command, and every template
// draws the same shape. Not a template itself: the runner knows those by name
// (count, list, progress, buttons, text).
import { Icon } from "../components/Icon";
import { failure, sentence } from "../lib/failure";
import { shown } from "../lib/format";

export interface Item {
  title: string;
  subtitle?: string;
  /** xbar's `color`: a name or "#rrggbb"; only the latter is drawn. */
  color?: string;
  /** How deep in xbar's menu ("--"): 0 at the top. */
  depth?: number;
  href?: string;
  refresh?: boolean;
  iconName?: string;
  [field: string]: unknown;
}

export interface Data {
  title?: string;
  text?: string;
  count?: number;
  /** 0..1 */
  progress?: number;
  urgent: boolean;
  items: Item[];
}

export interface Widget {
  title: string;
  template: string;
  app: string;
  kind: "badge" | "dbus" | "file" | "command";
}

interface Status {
  state: string;
  detail: unknown;
}

export const source = provider("source");
const status = source.subscribe<Status>("status");
const widget = source.subscribe<Widget>("widget");
const data = source.subscribe<Data>("data");

/** What a click did wrong, until the next one. */
export const complaint = signal("");

/** A click on item `index`: what the manifest's `on_item` says, or its link. */
export const activate = (index: number) => () =>
  source.call("activate", { index }, (r) => complaint.set(r.ok ? "" : sentence(failure(r.error, "para isso"))));

export const refresh = () => source.call("refresh", {}, (r) => r.ok || log(r.error));

/** Text that came from outside, with what would hide or reorder it shown. */
export const text = (s: unknown) => (s === undefined || s === null ? "" : shown(String(s)));

/** A color the theme can take: "#rrggbb" from the source, or the default. */
export const colorOf = (c: unknown, fallback: Color): Color =>
  typeof c === "string" && /^#[0-9a-fA-F]{6}$/.test(c) ? (c as Color) : fallback;

/** The title: the data's own, or the widget's from the manifest. */
export const titleOf = (d: Data) => text(d.title ?? widget()?.title ?? "");

const SAID: Record<string, string> = {
  starting: "começando…",
  unsupported: "este sistema não tem",
  missing: "ainda não há nada",
  error: "não deu para ler",
};

/** `body()` once there is data; a line that says why otherwise. */
export function Sourced(p: { body: (d: Data) => ViewNode }) {
  return () => {
    const s = status();
    const d = data();
    if (s && s.state !== "ok" && !(d && (d.items.length || d.title || d.count !== undefined))) {
      return (
        <Box direction="column" gap={2}>
          <Box gap={6} align="center">
            <Icon name={s.state === "error" ? "warning" : "info"} size={14} color="$textMuted" />
            <Label text={SAID[s.state] ?? s.state} size={12} color="$textMuted" />
            <Box grow />
            {widget()?.kind === "command" ? <Box onClick={refresh} hoverOpacity={0.8}><Icon name="arrow-clockwise" size={14} color="$textFaint" /></Box> : null}
          </Box>
          {typeof s.detail === "string" && s.detail ? <Label text={text(s.detail)} size={11} color="$textFaint" wrap lines={3} /> : null}
        </Box>
      );
    }
    if (!d) return <Label text={SAID.starting} size={12} color="$textMuted" />;
    return (
      <Box direction="column" gap={6}>
        {p.body(d)}
        {complaint() ? <Label text={complaint} size={11} color="$red" wrap lines={2} /> : null}
      </Box>
    );
  };
}
