// A column of widgets, one per offer in the registry.
const registry = provider("registry");
const widgets = () => registry.subscribe<{ app: string; name: string; title: string }[]>("widgets")() ?? [];

export default function Bar() {
  return (
    <Surface layer="top" anchor="top left bottom" width={280} exclusive={280}>
      <Box grow direction="column" gap={16} padding={12} bg="$surface">
        {() =>
          widgets().map((w) => (
            <Box key={`${w.app}/${w.name}`} direction="column" gap={6}>
              <Label text={w.title} size={11} weight="semibold" color="$textFaint" />
              <Widget app={w.app} name={w.name} />
            </Box>
          ))
        }
      </Box>
    </Surface>
  );
}
