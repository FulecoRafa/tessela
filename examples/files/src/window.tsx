// The window: places on the left, the current folder on the right as a tree.
// A folder opens in place and is listed when it does; a file opens with a
// second click or Enter. The keys are the tree's: arrows, Enter, typing a name.

import { ActionButton } from "@tessela/kit/components/ActionButton";
import { Icon } from "@tessela/kit/components/Icon";
import { ListRow } from "@tessela/kit/components/ListRow";
import type { Failure } from "@tessela/kit/lib/failure";
import { shown } from "@tessela/kit/lib/format";
import { glyphs } from "@tessela/kit/lib/glyphs";
import * as files from "./data/files";
import type { Entry, Listing } from "./data/files";

// Only a folder that opened: what failed should not be the first thing seen next time.
const last = shared("folder", "~", { store: true });
const current = signal(last.peek());
const selected = signal("");
const listing = signal<Listing>({ state: "loading" });
// The folders opened in the tree, as they were listed.
const inside = signal<Record<string, Listing>>({});

function go(path: string) {
  current.set(path);
  selected.set("");
  inside.set({});
  listing.set({ state: "loading" });
  files.list(path, (l) => {
    // A newer folder may have been asked for meanwhile.
    if (current() !== path) return;
    // The provider answers with the real path (`~` expanded).
    if (l.state === "ready") {
      current.set(l.path);
      last.set(l.path);
    }
    // Gone since it was remembered: that is no reason to open on an error.
    if (l.state === "failed" && GONE.includes(l.failure.cause) && path === last.peek() && path !== "~") {
      last.set("~");
      return go("~");
    }
    listing.set(l);
  });
}

const GONE = ["missing", "not-a-folder"];

const failed = (failure: Failure) => listing.set({ state: "failed", failure });

// The system's chooser asks nobody and grants what is chosen. It needs someone
// to grant it, and no grant reaches past the system's own permissions.
const PICKING_HELPS = ["kept", "person", "unanswered", "no-prompt"];

// Started to open a folder, it does not ask for the last one first: that would
// put a prompt for a folder nobody opened in front of the one that was.
const opening = onIntent("open-folder", ({ path }: { path: string }) => go(path));

const parent = (path: string) => path.split("/").slice(0, -1).join("/") || "/";

const settings = provider("settings");
const showSizes = () => settings.subscribe<{ showSizes?: boolean }>("own")()?.showSizes ?? true;

function size(bytes: number): string {
  if (bytes < 1024) return `${bytes} B`;
  if (bytes < 1024 ** 2) return `${(bytes / 1024).toFixed(0)} KB`;
  if (bytes < 1024 ** 3) return `${(bytes / 1024 ** 2).toFixed(1)} MB`;
  return `${(bytes / 1024 ** 3).toFixed(1)} GB`;
}

// Listed once, the first time it opens; closing and opening again shows the
// same listing. Going to another folder forgets them.
function opened({ id, open }: { id: string; open: boolean }) {
  if (!open || inside.peek()[id]) return;
  const at = current.peek();
  inside.set({ ...inside.peek(), [id]: { state: "loading" } });
  files.list(id, (l) => {
    if (current() !== at) return;
    inside.set({ ...inside.peek(), [id]: l });
  });
}

interface Item {
  id: string;
  label: string;
  icon?: string;
  detail?: string;
  branch?: boolean;
  children?: Item[];
}

// A folder's rows say what became of its listing while it is not ready.
function items(entries: Entry[], sizes: boolean): Item[] {
  const all = inside();
  return entries.map((e) => {
    if (!e.dir) {
      return { id: e.path, label: shown(e.name), icon: glyphs.file, detail: sizes ? size(e.size) : undefined };
    }
    const l = all[e.path];
    const children =
      l?.state === "ready"
        ? items(l.entries, sizes)
        : l?.state === "failed"
          ? [{ id: `${e.path}\0failed`, label: l.failure.title }]
          : l
            ? [{ id: `${e.path}\0loading`, label: "Carregando…" }]
            : undefined;
    return { id: e.path, label: shown(e.name), icon: glyphs.folder, branch: true, children };
  });
}

function Rows({ path, entries }: { path: string; entries: Entry[] }) {
  return (
    <Box grow direction="column" padding={8}>
      <Tree
        key={path}
        items={() => items(entries, showSizes())}
        selected={selected}
        iconFont="Phosphor-Fill"
        autofocus
        onSelect={({ id }: { id: string }) => selected.set(id)}
        onToggle={opened}
        onOpen={({ id }: { id: string }) => !id.includes("\0") && files.open(id, failed)}
      />
    </Box>
  );
}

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

function Folder() {
  return () => {
    const l = listing();
    switch (l.state) {
      case "loading":
        return <Message icon="hourglass" text="Carregando" />;
      case "failed": {
        const f = l.failure;
        const canPick = PICKING_HELPS.includes(f.cause);
        return (
          <Message
            icon={f.icon}
            text={f.title}
            hint={canPick ? `${f.hint} Escolher a pasta aqui libera só ela.` : f.hint}
          >
            <Box gap={8}>
              <ActionButton label="Tentar de novo" primary={!canPick} onClick={() => go(current())} />
              {canPick ? <ActionButton label="Escolher pasta" primary onClick={() => files.pick(go, failed)} /> : null}
            </Box>
          </Message>
        );
      }
      case "ready":
        return l.entries.length === 0 ? (
          <Message icon="folder-open" text="Pasta vazia" />
        ) : (
          <Rows path={l.path} entries={l.entries} />
        );
    }
  };
}

export default function FilesWindow() {
  if (!opening) go(current());
  return (
    <Window title={() => `${shown(current())} — Arquivos`} width={900} height={600} minWidth={480} minHeight={320}>
      <Box grow bg="$surface">
        <Box width={200} direction="column" gap={2} padding={8} bg="$sunken">
          {() =>
            files.places().map((p) => (
              <ListRow
                key={p.path}
                title={p.title}
                icon={p.icon}
                height={36}
                selected={() => current() === p.path}
                onClick={() => go(p.path)}
              />
            ))
          }
        </Box>
        <Box grow direction="column">
          <Box padding={[8, 12]} gap={8} align="center">
            <ActionButton label="↑" onClick={() => go(parent(current()))} />
            <Box grow minWidth={0}>
              <Label text={() => shown(current())} color="$textMuted" wrap />
            </Box>
          </Box>
          <Box height={1} bg="$divider" />
          <Folder />
        </Box>
      </Box>
    </Window>
  );
}
