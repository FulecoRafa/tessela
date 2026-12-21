// Layout and style cases, one per row: run under GPUI and under GTK
// (TESSELA_RENDERER=gtk) and compare the two screenshots.
const tick = signal(0);

function Case(props: { name: string; children: any }) {
  return (
    <Box direction="row" gap={8} align="center">
      <Box width={110}><Label text={props.name} size={11} color="$textMuted" /></Box>
      <Box grow direction="row" padding={2} border="$surfaceBorder">{props.children}</Box>
    </Box>
  );
}

function Chip(props: { t: string; bg?: string; width?: number | string }) {
  return (
    <Box padding={[2, 6]} bg={props.bg ?? "$raised"} radius={4} width={props.width}>
      <Label text={props.t} size={12} />
    </Box>
  );
}

export default function Parity() {
  return (
    <Window title="parity" width={560} height={640}>
      <Box grow direction="column" gap={6} padding={10} bg="$surface">
        <Case name="justify between">
          <Box grow direction="row" justify="between"><Chip t="a" /><Chip t="b" /><Chip t="c" /></Box>
        </Case>
        <Case name="justify center">
          <Box grow direction="row" justify="center" gap={4}><Chip t="a" /><Chip t="b" /></Box>
        </Case>
        <Case name="justify end">
          <Box grow direction="row" justify="end" gap={4}><Chip t="a" /><Chip t="b" /></Box>
        </Case>
        <Case name="align start/end">
          <Box grow direction="row" gap={4} align="start" height={40}><Chip t="top" /></Box>
          <Box grow direction="row" gap={4} align="end" height={40}><Chip t="bottom" /></Box>
        </Case>
        <Case name="stretch (default)">
          <Box grow direction="row" gap={4} height={36}><Chip t="tall" /><Chip t="tall too" /></Box>
        </Case>
        <Case name="wrap">
          <Box grow direction="row" wrap gap={4}>
            {["one", "two", "three", "four", "five", "six", "seven", "eight", "nine", "ten"].map((t) => <Chip t={t} />)}
          </Box>
        </Case>
        <Case name="width px / %">
          <Box grow direction="row" gap={4}><Chip t="80px" width={80} /><Chip t="50%" width="50%" /></Box>
        </Case>
        <Case name="grow / Spacer">
          <Row gap={4}><Chip t="left" /></Row><Spacer /><Box grow><Chip t="grow" bg="$yellow" /></Box>
        </Case>
        <Case name="maxWidth label">
          <Label text="a long label that should end in an ellipsis somewhere" maxWidth={180} />
        </Case>
        <Case name="wrap lines=2">
          <Box grow><Label wrap lines={2} text="a long label that wraps onto two lines and then ends in an ellipsis because there is far too much text for two lines here" /></Box>
        </Case>
        <Case name="place">
          <Box grow height={40} bg="$raised">
            <Box place={{ top: 4, left: 4 }}><Chip t="tl" bg="$cyan" /></Box>
            <Box place={{ right: 4, bottom: 4 }}><Chip t="br" bg="$cyan" /></Box>
          </Box>
        </Case>
        <Case name="radius/border/opacity">
          <Row gap={6}>
            <Box padding={6} radius={[0, 8, 0, 8]} border="$yellow"><Label text="radius" /></Box>
            <Box padding={6} opacity={0.4} bg="$raised"><Label text="opacity .4" /></Box>
            <Box padding={6} bg="$raised" hoverOpacity={0.5} hoverBg="$surfaceBorder"><Label text="hover me" /></Box>
          </Row>
        </Case>
        <Case name="Row / Column">
          <Row gap={6}><Text text="row" /><Column gap={2}><Text text="col 1" tone="muted" /><Text text="col 2" tone="accent" /></Column><Icon name="clock" /></Row>
        </Case>
        <Case name="weights">
          <Row gap={6}><Label text="medium" weight="medium" /><Label text="semibold" weight="semibold" /><Label text="bold" weight="bold" /><Label text="mono" font="monospace" /></Row>
        </Case>
        <Case name="pills">
          <Row gap={6}><Pill label="off" /><Pill icon="clock" label="on" active /><Button label={() => `btn ${tick()}`} onClick={() => tick.update((n) => n + 1)} /><Progress label="p" value={0.6} /></Row>
        </Case>
      </Box>
    </Window>
  );
}
