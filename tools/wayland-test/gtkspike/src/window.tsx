// A window with a field: what the guest holds is printed under it.
const text = signal("");
const submits = signal<string[]>([]);
const count = signal(0);

export default function Window_() {
  return (
    <Window title="Espiga GTK" width={600} height={300}>
      <Box grow direction="column" gap={10} padding={20} bg="$surface">
        <Input value={text} size={18} placeholder="escreva aqui"
          onChange={(e) => text.set(e.value)}
          onSubmit={(e) => submits.set([...submits(), e.value])} />
        <Label text={() => `texto=${JSON.stringify(text())}`} size={14} />
        <Label text={() => `enviados=${JSON.stringify(submits())}`} size={14} />
        <Box direction="row" gap={8}>
          <Box padding={8} radius={6} bg="$raised" hoverBg="$surfaceBorder" onClick={() => count.update((n) => n + 1)}>
            <Label text={() => `contador ${count()}`} size={14} />
          </Box>
        </Box>
      </Box>
    </Window>
  );
}
