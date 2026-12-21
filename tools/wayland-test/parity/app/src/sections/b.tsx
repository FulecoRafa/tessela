// Front B: Input and TextArea, with every text event echoed.
import type { Log } from "../log";

export function SectionB(p: { log: Log }) {
  const { on } = p.log;
  const text = signal("");
  const filled = signal("já tem texto");
  const secret = signal("");
  const upper = signal("");
  const area = signal("");
  return (
    <Box key="b" direction="column" gap={8} padding={10} bg="$raised" radius={8}>
      <Label text="B · input" size={13} weight="semibold" color="$textMuted" />
      <Input key="b-input" value={text} placeholder="escreva aqui" size={16} autofocus
        onChange={(e) => { text.set(e.value); on("b-input", "change")(e); }}
        onSubmit={on("b-input", "submit")}
        onKey={on("b-input", "key")} />
      <Label key="b-input-echo" text={() => `texto=${JSON.stringify(text())}`} />
      <Row key="b-row" gap={8}>
        <Input key="b-filled" value={filled} color="$cyan" size={13}
          onChange={(e) => { filled.set(e.value); on("b-filled", "change")(e); }} />
        <Input key="b-secret" value={secret} secret placeholder="senha"
          onChange={(e) => { secret.set(e.value); on("b-secret", "change")(e); }}
          onSubmit={on("b-secret", "submit")} />
        <Input key="b-upper" value={upper} placeholder="eco: maiúsculas"
          onChange={(e) => { upper.set(e.value.toUpperCase()); on("b-upper", "change")(e); }} />
      </Row>
      <Label text="B · textarea" size={13} weight="semibold" color="$textMuted" />
      <TextArea key="b-area" value={area} rows={4} size={14} color="$text" placeholder="várias linhas; Ctrl+Enter envia"
        onChange={(e) => { area.set(e.value); on("b-area", "change")(e); }}
        onSubmit={on("b-area", "submit")}
        onKey={on("b-area", "key")} />
      <Label key="b-area-echo" text={() => `área=${JSON.stringify(area())}`} />
    </Box>
  );
}
