// Front F: fixed-size targets for Highlight, Pick and the render probe, so
// their measured boxes have one right answer.
import type { Log } from "../log";

export function SectionF(p: { log: Log }) {
  const { on } = p.log;
  return (
    <Box key="f" direction="column" gap={8} padding={10} bg="$raised" radius={8}>
      <Label text="F · devtools targets" size={13} weight="semibold" color="$textMuted" />
      <Row key="f-row" gap={10}>
        <Box key="f-100x50" width={100} height={50} bg="$cyanTint" onClick={on("f-100x50", "click")} />
        <Box key="f-pad" padding={12} bg="$greenTint">
          <Box key="f-inner-40" width={40} height={40} bg="$green" />
        </Box>
        <Box key="f-scroll" width={120} maxHeight={60} scroll direction="column" bg="$sunken">
          <Box key="f-scroll-a" height={40} bg="$purpleTint" />
          <Box key="f-scroll-b" height={40} bg="$orangeTint" />
        </Box>
      </Row>
    </Box>
  );
}
