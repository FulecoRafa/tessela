// The window: places on the left, the current folder on the right. A click
// selects, a second one opens; the arrow goes up. Mouse only for now.

import { ActionButton } from "@tessela/kit/components/ActionButton";
import { Icon } from "@tessela/kit/components/Icon";
import { ListRow } from "@tessela/kit/components/ListRow";
import type { Failure } from "@tessela/kit/lib/failure";
import { shown } from "@tessela/kit/lib/format";
import * as files from "./data/files";
import type { Entry, Listing } from "./data/files";

// Only a folder that opened: what failed should not be the first thing seen next time.
const last = shared("folder", "~", { store: true });
const current = signal(last.peek());
const selected = signal("");
const listing = signal<Listing>({ state: "loading" });

function go(path: string) {
  current.set(path);
  selected.set("");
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

function Row({ entry }: { entry: Entry }) {
  const activate = () => (entry.dir ? go(entry.path) : files.open(entry.path, failed));
  return (
    <ListRow
      title={shown(entry.name)}
      icon={entry.dir ? "folder" : "file"}
      trailing={() => (entry.dir || !showSizes() ? "" : size(entry.size))}
      height={36}
      selected={() => selected() === entry.path}
      onClick={() => (selected() === entry.path ? activate() : selected.set(entry.path))}
    />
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
          <Box grow scroll direction="column" gap={2} padding={8}>
            {l.entries.map((entry) => (
              <Row key={entry.path} entry={entry} />
            ))}
          </Box>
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
