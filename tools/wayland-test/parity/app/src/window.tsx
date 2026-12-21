// The parity window: the log of this surface on top, then the sections of
// this run (src/only.ts). Every interactive node echoes into the log.
import { eventLog, shows } from "./log";
import { ONLY } from "./only";
import { SectionA } from "./sections/a";
import { SectionB } from "./sections/b";
import { SectionC } from "./sections/c";
import { SectionD } from "./sections/d";
import { SectionE } from "./sections/e";
import { SectionF } from "./sections/f";

const log = eventLog("window");
const visible = signal(true);

export default function Parity() {
  return (
    <Window title={`Paridade ${ONLY}`} width={1200} height={640} minWidth={640} minHeight={400}
      visible={visible} onClose={() => { log.push("window.close"); visible.set(false); }}>
      <Box key="root" grow direction="column" gap={8} padding={8} bg="$surface">
        <Box key="log-host" height={40} padding={[2, 6]} bg="$sunken" radius={4}>
          <Label key="log" text={log.text} size={12} font="monospace" wrap lines={2} color="$textBright" />
        </Box>
        <Box key="body" grow scroll direction="column" gap={10}>
          {shows("A") && <SectionA log={log} />}
          {shows("B") && <SectionB log={log} />}
          {shows("C") && <SectionC log={log} />}
          {shows("D") && <SectionD log={log} />}
          {shows("E") && <SectionE log={log} />}
          {shows("F") && <SectionF log={log} />}
        </Box>
      </Box>
    </Window>
  );
}
