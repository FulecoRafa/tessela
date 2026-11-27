// A field to drive from outside: what the guest holds is printed under it.
const text = signal("");
const pass = signal("");
const keys = signal<string[]>([]);
const submits = signal<string[]>([]);

export default function FieldTest() {
  return (
    <Window title="Campo" width={900} height={400}>
      <Box grow direction="column" gap={10} padding={20} bg="$surface">
        <Input value={text} size={18} onChange={(e) => text.set(e.value)}
          onSubmit={(e) => submits.set([...submits(), e.value])}
          onKey={(e) => keys.set([...keys(), e.key].slice(-8))} />
        <Label text={() => `texto=${JSON.stringify(text())}`} size={14} />
        <Input value={pass} secret size={18} onChange={(e) => pass.set(e.value)} />
        <Label text={() => `senha=${JSON.stringify(pass())}`} size={14} />
        <Label text={() => `teclas=${keys().join(",")}`} size={14} />
        <Label text={() => `enviados=${JSON.stringify(submits())}`} size={14} />
      </Box>
    </Window>
  );
}
