// Front E: a layer-shell bar (anchor, height, margin, exclusive) with a Popup
// that opens under a pill, and the bar's own event log.
import { eventLog } from "./log";

const log = eventLog("bar");
const open = signal(false);
const on = signal(false);

export default function Bar() {
  return (
    <Surface key="bar" layer="top" anchor="top left right" height={32} exclusive={32} margin={0}>
      <Box key="e-bar" grow direction="row" gap={8} padding={4} align="center" bg="$surface"
        onScroll={log.on("e-bar", "scroll")}>
        <Pill key="e-bar-pill" icon="calendar" label="popup" active={open} {...log.pointer("e-bar-pill")}
          onClick={(e) => { open.update((v) => !v); log.on("e-bar-pill", "click")(e); }} />
        <Popup key="e-popup" open={open} width={240}
          onDismiss={() => { open.set(false); log.push("e-popup.dismiss"); }}>
          <Box key="e-popup-body" direction="column" gap={6} padding={10} bg="$raised" radius={8}>
            <Label key="e-popup-title" text="um popup" weight="bold" />
            <Button key="e-popup-button" label="dentro" onClick={log.on("e-popup-button", "click")} />
          </Box>
        </Popup>
        <Button key="e-bar-button" label={() => (on() ? "on" : "off")}
          onClick={() => { on.update((v) => !v); log.push("e-bar-button.click"); }} />
        <Spacer />
        <Label key="bar-log" text={log.text} size={11} font="monospace" maxWidth={700} color="$textMuted" />
      </Box>
    </Surface>
  );
}
