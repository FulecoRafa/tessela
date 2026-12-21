// Front E, the window's part: a box dragged out as a file (the bar, its Popup
// and the panel are surfaces of their own: bar.tsx, panel.tsx).
import type { Log } from "../log";

export function SectionE(p: { log: Log }) {
  const { on } = p.log;
  return (
    <Box key="e" direction="column" gap={8} padding={10} bg="$raised" radius={8}>
      <Label text="E · window and drag" size={13} weight="semibold" color="$textMuted" />
      <Box key="e-drag" width={160} padding={10} bg="$raisedAlt" radius={6} drag={["/etc/os-release"]}
        onDragStart={on("e-drag", "dragstart")} onDragEnd={on("e-drag", "dragend")}>
        <Label text="arraste: /etc/os-release" />
      </Box>
    </Box>
  );
}
