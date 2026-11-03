// The permission request: one at a time, drawn only here.
import { ActionButton } from "@tessela/kit/components/ActionButton";
import { Icon } from "@tessela/kit/components/Icon";
import * as permissions from "./permissions";

export default function Prompt() {
  const first = memo(() => permissions.pending()[0] ?? null);
  return (
    <Surface layer="overlay" anchor="top" width={460} height={226} margin={[160, 0, 0, 0]} keyboard="exclusive" visible={() => first() !== null}>
      <Box grow direction="column" gap={14} padding={22} radius={20} bg="$surface" border="$surfaceBorder">
        {() => {
          const r = first();
          if (!r) return null;
          return (
            <Box grow direction="column" gap={14} key={r.id}>
              <Box gap={12} align="center">
                <Icon name="shield-check" size={26} color="$yellow" />
                <Box direction="column" gap={2} grow>
                  <Label text={`${r.app} pede permissão`} size={15} color="$textBright" />
                  <Label text={r.title} size={12} color="$textMuted" />
                  <Label text={`pelo provider ${r.provider}`} size={11} color="$textMuted" />
                </Box>
              </Box>
              {r.scope ? <Label text={r.scope} size={12} color="$text" maxWidth={410} /> : null}
              <Box grow />
              <Label text="Você pode mudar esta resposta em Configurações > Permissões." size={11} color="$textFaint" maxWidth={410} />
              <Box gap={8} justify="end">
                <ActionButton label="Negar" onClick={() => permissions.decide(r.id, "deny")} />
                <ActionButton label="Permitir uma vez" onClick={() => permissions.decide(r.id, "once")} />
                <ActionButton label="Permitir sempre" primary accent="$yellow" onClick={() => permissions.decide(r.id, "always")} />
              </Box>
            </Box>
          );
        }}
      </Box>
    </Surface>
  );
}
