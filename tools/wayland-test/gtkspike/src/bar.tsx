// A bar: core vocabulary (Row, Text, Pill, Button, Progress, Spacer) on a
// layer-shell surface. Clicks and the wheel change what it shows.
const count = signal(0);
const on = signal(false);
const level = signal(0.4);

export default function Bar() {
  return (
    <Surface layer="top" anchor="top left right" height={32} exclusive={32}>
      <Box grow direction="row" gap={8} padding={4} bg="$surface"
        onScroll={(e) => level.update((v) => Math.min(1, Math.max(0, v + e.delta / 10)))}>
        <Pill icon="clock" label={() => (on() ? "ligado" : "desligado")} active={on}
          onClick={() => on.update((v) => !v)} />
        <Button label={() => `cliques ${count()}`} onClick={() => count.update((n) => n + 1)} />
        <Spacer />
        <Text tone="muted" text={() => `nível ${Math.round(level() * 100)}%`} />
        <Progress value={level} />
      </Box>
    </Surface>
  );
}
