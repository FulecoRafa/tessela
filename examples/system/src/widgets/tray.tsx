// Other apps' tray icons (StatusNotifierItem), from `provider:tray`. Only
// those with an icon name: one that sends pixels alone shows its title.
import { Guarded } from "../status";

interface Item {
  key: string;
  id: string;
  title: string;
  icon: string;
  tooltip: string;
}

const tray = provider("tray");

export default function Tray() {
  return (
    <Guarded
      provider={tray}
      path="items"
      body={(items: Item[]) =>
        items.length === 0
          ? <Label text="nenhum ícone" size={12} color="$textMuted" />
          : (
            <Box gap={8} wrap>
              {items.map((i) => (
                <Box
                  key={i.key}
                  height={26}
                  padding={[0, 8]}
                  radius={13}
                  bg="$raised"
                  hoverOpacity={0.8}
                  align="center"
                  tooltip={i.tooltip || i.title}
                  onClick={() => tray.call("activate", { key: i.key }, (r) => r.ok || log(r.error))}
                  onMiddleClick={() => tray.call("secondaryActivate", { key: i.key }, (r) => r.ok || log(r.error))}
                >
                  <Label text={i.title || i.id} size={11} color="$text" />
                </Box>
              ))}
            </Box>
          )}
    />
  );
}
