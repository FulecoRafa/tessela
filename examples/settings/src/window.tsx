// The settings window: what was decided, and what happened.
import { ActionButton } from "@tessela/kit/components/ActionButton";
import { SectionTitle } from "@tessela/kit/components/SectionTitle";
import * as permissions from "./permissions";

const open = signal(false);
onIntent("open", () => open.set(true));

function Permissions() {
  return () => {
    const all = permissions.grants();
    if (all.length === 0) return <Label text="Nenhum app pediu nada ainda" color="$textMuted" />;
    return (
      <Box direction="column" gap={4}>
        {all.map((g) => (
          <Box key={`${g.app}/${g.permission}/${g.scope}`} height={46} padding={[0, 12]} gap={12} align="center" radius={12} hoverBg="$hover">
            <Box direction="column" gap={1} grow>
              <Label text={`${g.app} · ${g.permission}`} size={13} color="$textBright" />
              <Label text={g.scope || "em tudo"} size={11} color="$textFaint" maxWidth={420} />
            </Box>
            <Label text={g.allow ? "permitido" : "negado"} size={11} color={g.allow ? "$green" : "$red"} />
            <ActionButton label="Esquecer" onClick={() => permissions.revoke(g)} />
          </Box>
        ))}
      </Box>
    );
  };
}

function Trace() {
  return () => (
    <Box direction="column" gap={2}>
      {permissions.trace().slice(0, 30).map((t) => (
        <Label key={`${t.at}${t.method}${t.scope}`} size={11} color="$textMuted" text={`${t.app} → ${t.provider}.${t.method} · ${t.permission} ${t.scope} · ${t.decision}`} maxWidth={760} />
      ))}
    </Box>
  );
}

export default function SettingsWindow() {
  return (
    <Window title="Configurações" width={820} height={560} visible={open} onClose={() => open.set(false)}>
      <Box grow scroll direction="column" gap={18} padding={22} bg="$surface">
        <SectionTitle label="Permissões" />
        <Permissions />
        <SectionTitle label="Atividade" />
        <Trace />
      </Box>
    </Window>
  );
}
