// The battery, from `provider:power`.
import { Icon } from "@tessela/kit/components/Icon";
import { Meter } from "@tessela/kit/components/Meter";
import { Guarded } from "../status";

interface Battery {
  present: boolean;
  percent: number;
  state: string;
  secondsLeft: number | null;
}

const STATE: Record<string, string> = {
  charging: "carregando",
  discharging: "na bateria",
  full: "carregada",
  empty: "vazia",
  "pending-charge": "vai carregar",
  "pending-discharge": "na tomada",
};

const glyph = (b: Battery) =>
  b.state === "charging" ? "battery-charging"
  : b.percent >= 90 ? "battery-full"
  : b.percent >= 60 ? "battery-high"
  : b.percent >= 30 ? "battery-medium"
  : b.percent >= 10 ? "battery-low"
  : "battery-warning";

const left = (s: number | null) => {
  if (!s || s <= 0) return "";
  const h = Math.floor(s / 3600);
  const m = Math.round((s % 3600) / 60);
  return h > 0 ? `${h} h ${m} min` : `${m} min`;
};

export default function BatteryWidget() {
  return (
    <Guarded
      provider={provider("power")}
      path="battery"
      body={(b: Battery) =>
        !b.present
          ? <Label text="sem bateria" size={12} color="$textMuted" />
          : (
            <Box direction="column" gap={6}>
              <Box gap={8} align="center">
                <Icon name={glyph(b)} size={18} color={b.percent < 15 && b.state !== "charging" ? "$red" : "$text"} />
                <Label text={`${Math.round(b.percent)}%`} size={14} color="$textBright" />
                <Box grow />
                <Label text={[STATE[b.state] ?? b.state, left(b.secondsLeft)].filter(Boolean).join(" · ")} size={11} color="$textFaint" />
              </Box>
              <Meter value={b.percent / 100} accent={b.percent < 15 ? "$red" : "$green"} thickness={6} />
            </Box>
          )}
    />
  );
}
