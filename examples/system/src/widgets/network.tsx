// What the computer is connected to, from `provider:network`.
import { Icon } from "@tessela/kit/components/Icon";
import { Guarded } from "../status";

interface Network {
  state: string;
  connectivity: string;
  kind: string;
  name: string;
  strength: number | null;
}

const glyph = (n: Network) => {
  if (n.state !== "connected") return n.kind === "wifi" ? "wifi-slash" : "network-slash";
  if (n.kind === "wifi") {
    const s = n.strength ?? 100;
    return s >= 67 ? "wifi-high" : s >= 34 ? "wifi-medium" : "wifi-low";
  }
  return n.kind === "vpn" ? "globe" : "network";
};

const said = (n: Network) =>
  n.state === "connected"
    ? n.connectivity === "full" ? "conectado" : n.connectivity === "portal" ? "pede login" : "sem internet"
    : n.state === "connecting" ? "conectando…" : "desconectado";

export default function NetworkWidget() {
  return (
    <Guarded
      provider={provider("network")}
      path="network"
      body={(n: Network) => (
        <Box gap={10} align="center">
          <Icon name={glyph(n)} size={18} color={n.state === "connected" ? "$text" : "$textFaint"} />
          <Box direction="column" gap={2} grow>
            <Label text={n.name || "nenhuma rede"} size={13} color="$textBright" maxWidth={200} />
            <Label text={said(n)} size={11} color="$textFaint" />
          </Box>
        </Box>
      )}
    />
  );
}
