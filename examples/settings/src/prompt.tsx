// The permission request: one at a time, drawn only here.
import { ActionButton } from "@tessela/kit/components/ActionButton";
import { Icon } from "@tessela/kit/components/Icon";
import * as permissions from "./permissions";

// About two lines at this size. The end of a path says as much as its start, so
// the middle is what goes; `lines` still holds it if the letters run wide.
const SCOPE_CHARS = 90;

function elide(text: string) {
  const chars = Array.from(text);
  if (chars.length <= SCOPE_CHARS) return text;
  const half = Math.floor(SCOPE_CHARS / 2);
  return `${chars.slice(0, half).join("")}…${chars.slice(-half).join("")}`;
}

export default function Prompt() {
  const first = memo(() => permissions.pending()[0] ?? null);
  const waiting = () => permissions.pending().length - 1;
  return (
    <Surface layer="overlay" anchor="top" width={460} height={226} margin={[160, 0, 0, 0]} keyboard="exclusive" visible={() => first() !== null}>
      <Box grow direction="column" gap={14} padding={22} radius={20} bg="$surface" border="$surfaceBorder">
        {() => {
          const r = first();
          if (!r) return null;
          return (
            <Box grow direction="column" gap={12} key={r.id}>
              <Box gap={12} align="center">
                <Icon name="shield-check" size={26} color="$yellow" />
                <Box direction="column" gap={2} grow>
                  <Box gap={8} align="center">
                    <Box grow>
                      <Label text={`${r.app} pede permissão`} size={15} color="$textBright" maxWidth={250} />
                    </Box>
                    {() => (waiting() > 0 ? <Label text={`mais ${waiting()} na fila`} size={11} color="$yellow" /> : null)}
                  </Box>
                  <Label text={r.title} size={12} color="$textMuted" maxWidth={370} />
                  <Label text={`pelo serviço ${r.provider}`} size={11} color="$textMuted" maxWidth={370} />
                </Box>
              </Box>
              {r.scope ? (
                <Box>
                  <Label text={elide(r.scope)} size={12} color="$text" wrap lines={2} />
                </Box>
              ) : null}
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
