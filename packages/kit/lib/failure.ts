// What a call's error means to a person. The error itself is for whoever looks
// at the calls: it goes to the app's log (`tessela devtools console`), and the
// window shows a sentence that is true and says what can be done.
//
// Most refusals are not the person's, and that is the point of telling them
// apart: "você negou" to someone who denied nothing is a false accusation, and
// one with no way out, since a refusal kept is the only one that needs Settings.

export type Cause =
  // Permissions (`denied/<cause>: <permission>`).
  | "kept" // A decision kept from before.
  | "person" // Denied just now, in the prompt.
  | "unanswered" // Nobody answered in time. Nothing was kept: it asks again.
  | "no-prompt" // There was no way to ask.
  | "broker" // Who decides could not be reached: nothing was decided.
  | "refused" // Not something that gets asked. Also a plain `denied`, the gate's.
  | "system" // The system's own permissions, not this app's.
  // What a provider or the way to it answered.
  | "missing"
  | "not-a-folder"
  | "cannot-open"
  | "stopped" // The connection to the provider ended, with the call open.
  | "unavailable" // There is no such provider running.
  | "say" // Already written for a person, by the provider.
  | "other";

export interface Failure {
  cause: Cause;
  /** A lock where something is closed, a warning where something went wrong. */
  icon: string;
  title: string;
  hint: string;
}

const RELEASE = "Para liberar, use Configurações > Permissões > Esquecer.";
const DETAILS = "Se continuar, os detalhes ficam no registro do app.";

function causeOf(error: string): Cause {
  if (error === "service disconnected") return "stopped";
  if (/^service '.*' unavailable$/.test(error)) return "unavailable";
  const code = /^([a-z-]+(?:\/[a-z-]+)?)(?::|$)/.exec(error)?.[1] ?? "";
  if (code.startsWith("denied/")) {
    const cause = code.slice("denied/".length);
    const known = ["kept", "person", "unanswered", "no-prompt", "broker", "system"];
    return known.includes(cause) ? (cause as Cause) : "refused";
  }
  if (code === "denied") return "refused";
  return ["missing", "not-a-folder", "cannot-open", "say"].includes(code) ? (code as Cause) : "other";
}

function words(cause: Cause, what: string, error: string): { title: string; hint: string } {
  const denied = `Sem permissão ${what}`;
  switch (cause) {
    case "kept":
      return { title: denied, hint: `Ficou guardada a decisão de negar isto, então o app não pergunta de novo. ${RELEASE}` };
    case "person":
      return { title: denied, hint: `Você acabou de negar, e o app não vai perguntar de novo. ${RELEASE}` };
    case "unanswered":
      return { title: "O pedido de permissão expirou", hint: "Ninguém respondeu a tempo, e nada foi decidido. Tente de novo para ver o pedido outra vez." };
    case "no-prompt":
      return { title: "Não foi possível pedir a permissão", hint: "O pedido não pôde ser mostrado: confira se o app Configurações está instalado e tente de novo." };
    case "broker":
      return { title: "Não foi possível verificar a permissão", hint: "O sistema de permissões não respondeu, então nada foi liberado. Você não negou nada. Tente de novo em instantes; se continuar, veja se o app Configurações aponta algum problema." };
    case "refused":
      return { title: denied, hint: `O sistema recusou este pedido sem perguntar a você. ${DETAILS}` };
    case "system":
      return { title: "O sistema não deixa abrir isto", hint: "São as permissões do próprio sistema sobre este lugar, não uma decisão sua aqui. Confira-as lá e tente de novo." };
    case "missing":
      return { title: "Não encontrado", hint: "Pode ter sido movido ou apagado." };
    case "not-a-folder":
      return { title: "Isto não é uma pasta", hint: "Volte e escolha uma pasta." };
    case "cannot-open":
      return { title: "Não foi possível abrir", hint: `O programa do sistema que abre arquivos não pôde ser iniciado. ${DETAILS}` };
    case "stopped":
      return { title: "O serviço deste app parou", hint: "O pedido ficou sem resposta. Tente de novo em instantes." };
    case "unavailable":
      return { title: "O serviço deste app não está disponível", hint: `Feche o app, abra de novo e tente outra vez. ${DETAILS}` };
    case "say":
      return { title: error.slice("say:".length).trim(), hint: "" };
    case "other":
      return { title: "Não deu certo", hint: `Tente de novo. ${DETAILS}` };
  }
}

/**
 * For a call's error, once, when it arrives: this is what writes it to the log.
 * `what` completes "Sem permissão…": "para esta pasta".
 */
export function failure(error: string | undefined, what: string): Failure {
  const raw = error ?? "";
  log(`call failed: ${raw}`);
  const cause = causeOf(raw);
  const closed = ["kept", "person", "refused", "system"].includes(cause);
  return { cause, icon: closed ? "lock-key" : "warning", ...words(cause, what, raw) };
}

/** On one line, for where there is no room for two. */
export const sentence = (f: Failure) => (f.hint ? `${f.title}. ${f.hint}` : f.title);
