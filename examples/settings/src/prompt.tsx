// The permission request: one at a time, drawn only here.
import { ActionButton } from "@tessela/kit/components/ActionButton";
import { Icon } from "@tessela/kit/components/Icon";
import * as permissions from "./permissions";

// What is granted can sit anywhere in a scope, like a `.ssh` halfway down a long
// path, so all of it is there to read: the surface grows to show it, and past
// that it scrolls, with the end kept in sight.
const LINE = 15;
const MOST_LINES = 8;
const SCOPE_WIDTH = 392;
const END_CHARS = 48;

// The surface is sized before anything is laid out, so this lays it out by hand,
// on the high side: lines break at a `/` or a space, or anywhere in a word that
// is wider than a line. Too low only means scrolling sooner, as the scope gives
// way rather than the buttons.
function linesOf(scope: string) {
  let lines = 1;
  let used = 0;
  for (const word of scope.match(/\/?[^/\s]*\s?/g) ?? []) {
    let width = 0;
    for (const c of word) width += c > "\u007f" ? 13 : /[A-Zmw]/.test(c) ? 12 : 8;
    if (used > 0 && used + width > SCOPE_WIDTH) {
      lines++;
      used = 0;
    }
    used += width;
    while (used > SCOPE_WIDTH) {
      lines++;
      used -= SCOPE_WIDTH;
    }
  }
  return lines;
}

// At this many, the guess is too close to tell, so it says how to read the rest.
const scrolls = (lines: number) => lines >= MOST_LINES;

// What deserves a second look however long the path around it. Scopes are not
// always paths, and only paths can say this.
function warnings(scope: string) {
  if (!scope.startsWith("/")) return [];
  const out: string[] = [];
  const base = scope.replace(/\/+$/, "");
  if (ctx.home === base || ctx.home.startsWith(`${base}/`)) out.push("Inclui toda a sua pasta pessoal.");
  const hidden = base.split("/").filter((part) => part.startsWith("."));
  if (hidden.length > 0) out.push(`Inclui ${hidden.length > 1 ? "pastas ocultas" : "pasta oculta"}: ${hidden.join(", ")}`);
  return out;
}

// Header, buttons, the note, and the gaps between them.
const FRAME = 186;

function heightOf(scope: string) {
  if (!scope) return FRAME;
  const lines = linesOf(scope);
  const end = scrolls(lines) ? 50 : 0;
  return FRAME + 16 + Math.min(lines, MOST_LINES) * LINE + end + warnings(scope).length * 26;
}

function Scope(p: { scope: string }) {
  const chars = Array.from(p.scope);
  const lines = linesOf(p.scope);
  return (
    <Box direction="column" gap={6}>
      <Box scroll direction="column" maxHeight={Math.min(lines, MOST_LINES) * LINE + 16} padding={8} radius={10} bg="$sunken">
        {/* A wrapped label directly in here gives way to the height, and then nothing overflows to scroll to. */}
        <Box direction="column">
          <Label text={p.scope} size={12} color="$text" wrap />
        </Box>
      </Box>
      {scrolls(lines) ? (
        <Box direction="column" gap={2}>
          <Label text={`Termina em …${chars.slice(-END_CHARS).join("")}`} size={11} color="$text" wrap lines={2} />
          <Label text={`São ${chars.length} caracteres: role o texto para ler tudo.`} size={11} color="$textMuted" />
        </Box>
      ) : null}
      {warnings(p.scope).map((w) => <Label key={w} text={w} size={11} color="$yellow" wrap lines={2} />)}
    </Box>
  );
}

export default function Prompt() {
  const first = memo(() => permissions.pending()[0] ?? null);
  const waiting = () => permissions.pending().length - 1;
  const height = () => heightOf(first()?.scope ?? "");
  return (
    <Surface layer="overlay" anchor="top" width={460} height={height} margin={() => [height() > 320 ? 80 : 160, 0, 0, 0]} keyboard="exclusive" visible={() => first() !== null}>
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
              {r.scope ? <Scope scope={r.scope} /> : null}
              <Box grow />
              {permissions.eachTime(r) ? (
                <Label text="A senha, se o sistema pedir, vai para a janela do próprio sistema, não para o Tessela." size={11} color="$textFaint" maxWidth={410} wrap />
              ) : (
                <Label text="Você pode mudar esta resposta em Configurações > Permissões." size={11} color="$textFaint" maxWidth={410} />
              )}
              <Box gap={8} justify="end">
                <ActionButton label="Negar" onClick={() => permissions.decide(r.id, "deny")} />
                {permissions.eachTime(r) ? (
                  <ActionButton label="Permitir desta vez" primary accent="$yellow" onClick={() => permissions.decide(r.id, "once")} />
                ) : (
                  <>
                    <ActionButton label="Permitir uma vez" onClick={() => permissions.decide(r.id, "once")} />
                    <ActionButton label="Permitir sempre" primary accent="$yellow" onClick={() => permissions.decide(r.id, "always")} />
                  </>
                )}
              </Box>
            </Box>
          );
        }}
      </Box>
    </Surface>
  );
}
