// The window: notebooks on the left, the open one's notes on the right.
// Everything it knows comes from a provider written in JavaScript, through the
// gate; "Apagar tudo" calls a method the manifest maps to nothing, on purpose.
// A note is written in a TextArea and read as Markdown.

import { ActionButton } from "@tessela/kit/components/ActionButton";
import { Icon } from "@tessela/kit/components/Icon";
import { ListRow } from "@tessela/kit/components/ListRow";
import { failure, sentence, type Failure } from "@tessela/kit/lib/failure";

interface Note {
  id: number;
  text: string;
}

type Page = { state: "loading" } | { state: "failed"; failure: Failure } | { state: "ready"; notes: Note[] };

const STARTERS = ["casa", "trabalho"];
const notes = provider("notes");

const open = persist("open", "casa");
const page = signal<Page>({ state: "loading" });
const draft = signal("");
const complaint = signal("");

const notebooks = () => {
  const known = notes.subscribe<string[]>("notebooks")() ?? [];
  return [...new Set([...STARTERS, ...known])].sort();
};

function load() {
  const notebook = open();
  notes.call<Note[]>("list", { notebook }, (r) => {
    if (open() !== notebook) return;
    page.set(r.ok ? { state: "ready", notes: r.value ?? [] } : { state: "failed", failure: failure(r.error, "para este caderno") });
  });
}

function go(notebook: string) {
  open.set(notebook);
  complaint.set("");
  page.set({ state: "loading" });
  load();
}

const after = (r: { ok: boolean; error?: string }) => {
  complaint.set(r.ok ? "" : sentence(failure(r.error, "para escrever aqui")));
  if (r.ok) load();
};

// The text stays until it is written: a no must not cost the person their note.
// A prompt can stand for a while, so Ctrl+Enter again waits, and what was
// typed meanwhile is not what was saved.
let adding = false;

function add() {
  const text = draft().trim();
  if (!text || adding) return;
  adding = true;
  notes.call("add", { notebook: open(), text }, (r) => {
    adding = false;
    if (r.ok && draft().trim() === text) draft.set("");
    after(r);
  });
}

// A link in a note is only news to the app: opening it is not this example's
// to do, and the renderer opens nothing by itself.
const linked = ({ href }: { href: string }) => complaint.set(`Link não aberto: ${href}`);

const wipe = () =>
  notes.call("wipe", {}, (r) => {
    if (r.ok) return complaint.set("Apagou tudo!");
    const f = failure(r.error, "para apagar tudo");
    complaint.set(f.cause === "refused" ? "Nada foi apagado: o sistema não deixa este app fazer isso" : `Nada foi apagado. ${sentence(f)}`);
  });

function Message(p: { icon: string; text: string; hint?: string; children?: Child }) {
  return (
    <Box grow direction="column" gap={12} align="center" justify="center">
      <Icon name={p.icon} size={40} color="$textFaint" />
      <Label text={p.text} color="$textMuted" />
      {p.hint ? (
        <Box width="100%" padding={[0, 24]} justify="center">
          <Label text={p.hint} size={11} color="$textFaint" wrap />
        </Box>
      ) : null}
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
      case "failed":
        return (
          <Message icon={p.failure.icon} text={p.failure.title} hint={p.failure.hint}>
            <ActionButton label="Tentar de novo" primary onClick={() => go(open())} />
          </Message>
        );
      case "ready":
        return p.notes.length === 0 ? (
          <Message icon="note" text="Caderno vazio" />
        ) : (
          <Box grow scroll direction="column" gap={2} padding={8}>
            {p.notes.map((note) => (
              <Box key={note.id} padding={[8, 12]} gap={8} align="start">
                <Box grow direction="column">
                  <Markdown source={note.text} onLink={linked} />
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
          <Box padding={[8, 12]} gap={8} align="end">
            <Box grow direction="column">
              <TextArea
                value={draft}
                rows={3}
                placeholder="Nova nota, em Markdown (Ctrl+Enter anota)"
                onChange={(e) => draft.set(e.value)}
                onSubmit={add}
              />
            </Box>
            <ActionButton label="Anotar" primary onClick={add} />
          </Box>
          <Box height={1} bg="$divider" />
          <Notes />
          {() => (complaint() ? <Label text={complaint} size={11} color="$red" wrap /> : null)}
        </Box>
      </Box>
    </Window>
  );
}
