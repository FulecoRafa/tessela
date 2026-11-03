// The window: notebooks on the left, the open one's notes on the right.
// Everything it knows comes from a provider written in JavaScript, through the
// gate; "Apagar tudo" calls a method the manifest maps to nothing, on purpose.

import { ActionButton } from "@tessela/kit/components/ActionButton";
import { Icon } from "@tessela/kit/components/Icon";
import { ListRow } from "@tessela/kit/components/ListRow";

interface Note {
  id: number;
  text: string;
}

type Page = { state: "loading" } | { state: "denied" } | { state: "error"; message: string } | { state: "ready"; notes: Note[] };

const STARTERS = ["casa", "trabalho"];
const notes = provider("notes");

const open = persist("open", "casa");
const page = signal<Page>({ state: "loading" });
const draft = signal("");
const complaint = signal("");

const isDenied = (error?: string) => (error ?? "").startsWith("denied");

const notebooks = () => {
  const known = notes.subscribe<string[]>("notebooks")() ?? [];
  return [...new Set([...STARTERS, ...known])].sort();
};

function load() {
  const notebook = open();
  notes.call<Note[]>("list", { notebook }, (r) => {
    if (open() !== notebook) return;
    if (r.ok) page.set({ state: "ready", notes: r.value ?? [] });
    else page.set(isDenied(r.error) ? { state: "denied" } : { state: "error", message: r.error ?? "" });
  });
}

function go(notebook: string) {
  open.set(notebook);
  complaint.set("");
  page.set({ state: "loading" });
  load();
}

const after = (r: { ok: boolean; error?: string }) => {
  complaint.set(r.ok ? "" : isDenied(r.error) ? "Sem permissão para escrever aqui" : (r.error ?? ""));
  if (r.ok) load();
};

function add() {
  const text = draft().trim();
  if (!text) return;
  draft.set("");
  notes.call("add", { notebook: open(), text }, after);
}

const wipe = () => notes.call("wipe", {}, (r) => complaint.set(r.ok ? "Apagou tudo!" : (r.error ?? "")));

function Message(p: { icon: string; text: string; children?: unknown }) {
  return (
    <Box grow direction="column" gap={12} align="center" justify="center">
      <Icon name={p.icon} size={40} color="$textFaint" />
      <Label text={p.text} color="$textMuted" />
      {p.children}
    </Box>
  );
}

function Notes() {
  return () => {
    const p = page();
    switch (p.state) {
      case "loading":
        return <Message icon="hourglass" text="Esperando" />;
      case "denied":
        return (
          <Message icon="lock-key" text="Sem permissão para este caderno">
            <ActionButton label="Pedir de novo" primary onClick={load} />
          </Message>
        );
      case "error":
        return <Message icon="warning" text={p.message} />;
      case "ready":
        return p.notes.length === 0 ? (
          <Message icon="note" text="Caderno vazio" />
        ) : (
          <Box grow scroll direction="column" gap={2} padding={8}>
            {p.notes.map((note) => (
              <Box key={note.id} height={36} padding={[0, 12]} gap={8} align="center">
                <Box grow>
                  <Label text={note.text} />
                </Box>
                <ActionButton label="Apagar" onClick={() => notes.call("remove", { notebook: open(), id: note.id }, after)} />
              </Box>
            ))}
          </Box>
        );
    }
  };
}

export default function NotesWindow() {
  load();
  return (
    <Window title={() => `${open()} — Notas`} width={720} height={480} minWidth={420} minHeight={280}>
      <Box grow bg="$surface">
        <Box width={180} direction="column" gap={2} padding={8} bg="$sunken">
          {() =>
            notebooks().map((n) => (
              <ListRow key={n} title={n} icon="notebook" height={36} selected={() => open() === n} onClick={() => go(n)} />
            ))
          }
          <Box grow />
          <ActionButton label="Apagar tudo" accent="$red" onClick={wipe} />
        </Box>
        <Box grow direction="column">
          <Box height={44} padding={[0, 12]} gap={8} align="center">
            <Box grow>
              <Input value={draft} placeholder="Nova nota" onChange={(e) => draft.set(e.value)} onSubmit={add} />
            </Box>
            <ActionButton label="Anotar" primary onClick={add} />
          </Box>
          <Box height={1} bg="$divider" />
          <Notes />
          {() => (complaint() ? <Label text={complaint} size={11} color="$red" /> : null)}
        </Box>
      </Box>
    </Window>
  );
}
