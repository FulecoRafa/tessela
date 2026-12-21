// Front D: Markdown and Tree.
import type { Log } from "../log";

const SOURCE = `# Título
Um parágrafo com **negrito**, *itálico*, \`código\` e um [link](https://example.org).

- item um
- item dois

\`\`\`
bloco de código
\`\`\`
`;

const ITEMS = [
  { id: "src", label: "src", icon: "", branch: true, open: true, children: [
    { id: "main", label: "main.rs", detail: "2 KB" },
    { id: "lib", label: "lib.rs", detail: "9 KB" },
  ] },
  { id: "docs", label: "docs", branch: true, children: [{ id: "adr", label: "adr.md" }] },
  { id: "readme", label: "README.md", detail: "1 KB" },
];

export function SectionD(p: { log: Log }) {
  const { on } = p.log;
  const sel = signal("main");
  return (
    <Box key="d" direction="row" gap={10} padding={10} bg="$raised" radius={8}>
      <Box key="d-md-host" width={420} direction="column" gap={6}>
        <Label text="D · markdown" size={13} weight="semibold" color="$textMuted" />
        <Markdown key="d-md" source={SOURCE} size={14} color="$text" onLink={on("d-md", "link")} />
        <Markdown key="d-md-small" source="texto *pequeno* e [outro](https://example.com/b)" size={11} color="$textMuted" />
      </Box>
      <Box key="d-tree-host" width={300} height={220} direction="column" gap={6}>
        <Label text="D · tree" size={13} weight="semibold" color="$textMuted" />
        <Tree key="d-tree" items={ITEMS} selected={sel} size={14} iconFont="Phosphor-Fill" autofocus
          onSelect={(e) => { sel.set(e.id); on("d-tree", "select")(e); }}
          onToggle={on("d-tree", "toggle")}
          onOpen={on("d-tree", "open")} />
      </Box>
    </Box>
  );
}
