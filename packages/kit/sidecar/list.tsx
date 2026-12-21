// The items, each a row a click acts on (`on_item`, or the item's link).
import { ListRow } from "../components/ListRow";
import { activate, colorOf, Sourced, text, titleOf } from "./shared";

const SHOWN = 8;

export default function List() {
  return (
    <Sourced
      body={(d) => (
        <Box direction="column" gap={2}>
          <Box gap={6} align="center">
            <Label text={titleOf(d)} size={12} color={d.urgent ? "$red" : "$textMuted"} />
            <Box grow />
            {d.count !== undefined ? <Label text={String(d.count)} size={11} color="$textFaint" /> : null}
          </Box>
          {d.items.length === 0
            ? <Label text={text(d.text) || "nada por aqui"} size={12} color="$textFaint" />
            : d.items.slice(0, SHOWN).map((item, i) => (
              <Box key={String(i)} padding={[0, 0, 0, (item.depth ?? 0) * 12]}>
                <ListRow
                  title={text(item.title)}
                  subtitle={item.subtitle ? text(item.subtitle) : undefined}
                  icon={item.iconName ? String(item.iconName) : "dot-outline"}
                  iconColor={colorOf(item.color, "$textFaint")}
                  height={36}
                  onClick={activate(i)}
                />
              </Box>
            ))}
          {d.items.length > SHOWN ? <Label text={`e mais ${d.items.length - SHOWN}`} size={11} color="$textFaint" /> : null}
        </Box>
      )}
    />
  );
}
