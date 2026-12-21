// Front E: an overlay panel over the bar, bottom right (so where it is has
// one answer), taking the keyboard on demand, with its own log.
import { eventLog } from "./log";

const log = eventLog("panel");
const visible = signal(true);
const text = signal("");

export default function Panel() {
  return (
    <Surface key="panel" layer="overlay" anchor="bottom right" width={320} height={170}
      margin={[0, 16, 16, 0]} keyboard="on-demand" visible={visible}
      onDismiss={() => log.push("panel.dismiss")}>
      <Box key="e-panel" grow direction="column" gap={6} padding={10} bg="$raised" border="$surfaceBorder" radius={10}>
        <Label key="e-panel-title" text="painel" weight="bold" />
        <Input key="e-panel-input" value={text} placeholder="foco sob demanda"
          onChange={(e) => { text.set(e.value); log.on("e-panel-input", "change")(e); }} />
        <Button key="e-panel-hide" label="esconder" onClick={() => { log.push("e-panel-hide.click"); visible.set(false); }} />
        <Label key="panel-log" text={log.text} size={11} font="monospace" wrap lines={2} color="$textMuted" />
      </Box>
    </Surface>
  );
}
