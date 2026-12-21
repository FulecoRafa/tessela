// Front A: core kinds, Box layout and style, Label, pointer events.
import type { Log } from "../log";

const Head = (p: { text: string }) => <Label text={p.text} size={13} weight="semibold" color="$textMuted" />;

export function SectionA(p: { log: Log }) {
  const { on, pointer } = p.log;
  const pillOn = signal(true);
  const level = signal(0.5);
  return (
    <Box key="a" direction="column" gap={10} padding={10} bg="$raised" radius={8}>
      <Head text="A · core" />
      <Row key="a-core" gap={8}>
        <Text key="a-text-normal" text="normal" />
        <Text key="a-text-muted" text="muted" tone="muted" />
        <Text key="a-text-accent" text="accent" tone="accent" />
        <Text key="a-text-warning" text="warning" tone="warning" />
        <Text key="a-text-critical" text="critical" tone="critical" />
        <Icon key="a-icon-clock" name="clock" />
        <Icon key="a-icon-battery" name="battery" tone="accent" />
        <Icon key="a-icon-warning" name="warning" tone="warning" />
        <Icon key="a-icon-unknown" name="no-such-icon" tone="critical" />
        <Spacer key="a-spacer" />
        <Progress key="a-progress-0" value={0} />
        <Progress key="a-progress-half" value={level} label="metade" />
        <Progress key="a-progress-full" value={1} label="cheio" />
      </Row>
      <Row key="a-buttons" gap={8}>
        <Pill key="a-pill" icon="bolt" label={() => (pillOn() ? "ligado" : "desligado")} active={pillOn}
          {...pointer("a-pill")} onClick={(e) => { pillOn.update((v) => !v); on("a-pill", "click")(e); }} />
        <Pill key="a-pill-off" icon="leaf" label="inativo" active={false} />
        <Button key="a-button" label="botão" {...pointer("a-button")}
          onScroll={(e) => { level.update((v) => Math.min(1, Math.max(0, v + e.delta / 10))); on("a-button", "scroll")(e); }} />
        {/* Error is the host's own kind (a widget that failed): a guest cannot write it. */}
      </Row>
      <Column key="a-column" gap={2}>
        <Text key="a-col-1" text="coluna 1" />
        <Text key="a-col-2" text="coluna 2" />
      </Column>

      <Head text="A · layout" />
      <Box key="a-layout" direction="row" gap={8} wrap>
        <Box key="a-pad-num" padding={8} bg="$raisedAlt"><Label text="padding 8" /></Box>
        <Box key="a-pad-vh" padding={[4, 16]} bg="$raisedAlt"><Label text="[4,16]" /></Box>
        <Box key="a-pad-4" padding={[2, 4, 8, 16]} bg="$raisedAlt"><Label text="[2,4,8,16]" /></Box>
        <Box key="a-fixed" width={120} height={40} bg="$raisedAlt" align="center" justify="center">
          <Label key="a-fixed-label" text="120×40 centro" />
        </Box>
        <Box key="a-pct" width="20%" height={40} bg="$sunken" justify="end" align="end">
          <Label text="20% fim" />
        </Box>
        <Box key="a-min" minWidth={140} bg="$sunken"><Label text="minWidth 140" /></Box>
        <Box key="a-max" maxWidth={90} bg="$sunken"><Label text="maxWidth 90 com texto longo" /></Box>
        <Box key="a-between" width={200} direction="row" justify="between" bg="$sunken">
          <Label text="a" /><Label text="b" /><Label text="c" />
        </Box>
        <Box key="a-stretch" height={50} direction="row" align="stretch" gap={4} bg="$sunken">
          <Box key="a-stretch-child" width={30} bg="$cyan" />
          <Box key="a-start-child" width={30} height={20} bg="$green" />
        </Box>
        <Box key="a-scroll" maxHeight={48} scroll direction="column" bg="$sunken" width={120}>
          <Label text="linha 1" /><Label text="linha 2" /><Label text="linha 3" /><Label text="linha 4" /><Label text="linha 5" />
        </Box>
        <Box key="a-place-host" width={120} height={48} bg="$sunken">
          <Box key="a-place" place={{ right: 4, bottom: 4 }} padding={2} bg="$orange"><Label text="place" color="$onAccent" /></Box>
        </Box>
        <Box key="a-short-host" direction="column" gap={2}>
          {/* height is kept with content taller than it: the label after does not move down */}
          <Box key="a-short" height={24} direction="column" bg="$sunken" width={80}>
            <Label text="alta 1" /><Label text="alta 2" /><Label text="alta 3" />
          </Box>
          <Label key="a-after-short" text="depois" />
        </Box>
      </Box>
      <Box key="a-grow-row" direction="row" gap={4} bg="$sunken">
        <Box key="a-grow" grow bg="$purpleTint" padding={4}><Label text="grow" /></Box>
        <Box key="a-nogrow" bg="$yellowTint" padding={4}><Label text="fixo" /></Box>
      </Box>

      <Head text="A · style" />
      <Row key="a-style" gap={8}>
        <Box key="a-bg-hex" padding={6} bg="#ff8800" radius={4}><Label text="#ff8800" color="#000000" /></Box>
        <Box key="a-border" padding={6} border="$surfaceBorder" radius={[0, 8, 0, 8]}><Label text="borda" /></Box>
        <Box key="a-opacity" padding={6} bg="$green" opacity={0.4}><Label text="opacity .4" /></Box>
        <Box key="a-hover" padding={6} bg="$raisedAlt" hoverBg="$hover" hoverOpacity={0.7} tooltip="uma dica">
          <Label text="hover/tooltip" />
        </Box>
        <Box key="a-tokens" padding={6} bg="$redTint" border="$red" radius={12}><Label text="$redTint" color="$red" /></Box>
      </Row>

      <Head text="A · label" />
      <Box key="a-labels" direction="row" gap={8} align="end">
        <Label key="a-label-size" text="tamanho 20" size={20} color="$textBright" />
        <Label key="a-label-normal" text="normal" weight="normal" />
        <Label key="a-label-medium" text="medium" weight="medium" />
        <Label key="a-label-semibold" text="semibold" weight="semibold" />
        <Label key="a-label-bold" text="bold" weight="bold" />
        <Label key="a-label-mono" text="mono" font="monospace" />
        <Label key="a-label-maxw" text="largura máxima de oitenta" maxWidth={80} />
        <Box key="a-wrap-host" width={150}>
          <Label key="a-label-wrap" wrap lines={2} color="$textFaint"
            text="um texto longo que quebra em linhas e é cortado depois da segunda com reticências" />
        </Box>
      </Box>

      <Head text="A · events" />
      <Row key="a-events" gap={8}>
        <Box key="a-box-events" padding={10} bg="$raisedAlt" radius={6}
          onClick={on("a-box-events", "click")}
          onRightClick={on("a-box-events", "rightclick")}
          onMiddleClick={on("a-box-events", "middleclick")}
          onScroll={on("a-box-events", "scroll")}>
          <Label text="caixa: clique, direito, meio, roda" />
        </Box>
        <Box key="a-outer" padding={10} bg="$sunken" onClick={on("a-outer", "click")}>
          <Box key="a-inner" padding={6} bg="$hover" onClick={on("a-inner", "click")}>
            <Label text="aninhada" />
          </Box>
        </Box>
      </Row>
    </Box>
  );
}
