// The settings window: a page for each app that has settings, what was
// decided, and what happened. All of it drawn from data: no app's code runs here.
import { ActionButton } from "@tessela/kit/components/ActionButton";
import { Toggle } from "@tessela/kit/components/Toggle";
import { hm, shortDate } from "@tessela/kit/lib/format";
import * as permissions from "./permissions";
import type { Field, Tab } from "./permissions";

const open = signal(false);
onIntent("open", () => open.set(true));

const page = signal("global/Aparência");
// The field whose last value was refused, and why. Out here because a page is
// drawn again whenever any setting changes.
const refused = signal<{ id: string; why: string } | null>(null);

// A window can be any width. What does not fit beside the title goes below it,
// so nothing has to give way to anything else.
function Row(p: { title: string; children: Child }) {
  return (
    <Box wrap justify="between" padding={[9, 12]} gap={8} align="center" radius={12} hoverBg="$hover">
      <Label text={p.title} size={13} color="$textBright" wrap />
      <Box wrap gap={8} align="center" minWidth={0}>{p.children}</Box>
    </Box>
  );
}

// Trying again only helps when the store is busy: a person should not be told
// to wait for a file that will never take it.
function notDone(what: string, error?: string) {
  const e = error ?? "";
  if (e.includes("does not take")) return `${what}: este campo não aceita esse valor.`;
  if (e.includes("locked") || e.includes("busy")) return `${what}: as configurações estão em uso. Tente de novo em instantes.`;
  if (e.includes("readonly")) return `${what}: o arquivo das configurações não aceita escrita.`;
  return e ? `${what}: ${e}` : `${what}.`;
}

function Control(p: { space: string; field: Field }) {
  const { space, field } = p;
  const id = `${space}/${field.key}`;
  const submit = (v: unknown) => {
    refused.set(null);
    permissions.setSetting(space, field.key, v, (r) => {
      if (r.ok) return;
      log(`setting ${id} not saved: ${r.error}`);
      refused.set({ id, why: notDone("Não foi salvo", r.error) });
    });
  };
  // Below the control: above it, a field would be drawn anew and lose what was typed.
  const said = () => {
    const r = refused();
    return r?.id === id ? <Label text={r.why} size={11} color="$red" wrap lines={3} maxWidth={220} /> : null;
  };
  if (field.type === "bool") {
    return (
      <Box direction="column" gap={4} align="end" minWidth={0}>
        <Toggle checked={field.value === true} onToggle={submit} />
        {said}
      </Box>
    );
  }
  if (field.type === "choice") {
    return (
      <Box direction="column" gap={4} minWidth={0}>
        <Box wrap gap={6} minWidth={0}>
          {field.options.map((o) => <ActionButton key={o} label={field.labels?.[o] ?? o} primary={o === field.value} onClick={() => submit(o)} />)}
        </Box>
        {said}
      </Box>
    );
  }
  return (
    <Box direction="column" gap={4} width={220}>
      <Input
        value={String(field.value)}
        size={13}
        onChange={() => {
          if (refused()?.id === id) refused.set(null);
        }}
        onSubmit={(e) => {
          if (field.type === "text") return submit(e.value);
          const n = Number(e.value);
          if (e.value.trim() !== "" && Number.isFinite(n)) submit(n);
          else refused.set({ id, why: "Digite um número, como 12 ou 1.5" });
        }}
      />
      {said}
    </Box>
  );
}

function Settings(p: { tab: Tab }) {
  const reset = (space: string, key: string) => {
    const id = `${space}/${key}`;
    refused.set(null);
    permissions.resetSetting(space, key, (r) => {
      if (r.ok) return;
      log(`setting ${id} not reset: ${r.error}`);
      refused.set({ id, why: notDone("Não voltou ao padrão", r.error) });
    });
  };
  return (
    <Box direction="column" gap={4}>
      {p.tab.fields.map((f) => (
        <Row key={f.key} title={f.title}>
          <Control space={p.tab.space} field={f} />
          {f.layer === "user" ? <ActionButton label="Padrão" onClick={() => reset(p.tab.space, f.key)} /> : null}
        </Row>
      ))}
    </Box>
  );
}

// Rows outlive the app, and whoever takes its name later inherits them.
const NotInstalled = () => <Label text="app não instalado" size={11} color="$yellow" />;

// Taking a decision back means knowing which one: title and scope are never cut,
// however long, and what acts on them goes below when there is no room beside.
function Decision(p: { title: string; scope?: string; children: Child }) {
  return (
    <Box direction="column" padding={[8, 12]} gap={2} radius={12} hoverBg="$hover">
      <Box wrap justify="between" gap={8} align="center">
        <Label text={p.title} size={13} color="$textBright" wrap />
        <Box gap={12} align="center">{p.children}</Box>
      </Box>
      {p.scope ? <Label text={p.scope} size={11} color="$textMuted" wrap /> : null}
    </Box>
  );
}

function Permissions() {
  const all = permissions.grants();
  const gone = permissions.leftBehind();
  if (all.length === 0 && gone.length === 0) {
    return (
      <Box direction="column" gap={4}>
        <Label text="Nenhuma decisão guardada" color="$textMuted" />
        <Label text="Permitir sempre e Negar ficam aqui até você esquecer." size={11} color="$textFaint" wrap />
      </Box>
    );
  }
  return (
    <Box direction="column" gap={4}>
      {all.map((g) => (
        <Decision key={`${g.app}/${g.provider}/${g.permission}/${g.scope}`} title={`${g.app} · ${permissions.titleOf(g)}`} scope={g.scope ? g.shown_scope ?? g.scope : undefined}>
          {g.installed ? null : <NotInstalled />}
          <Label text={g.allow ? "permitido" : "negado"} size={11} color={g.allow ? "$green" : "$red"} />
          <ActionButton label="Esquecer" onClick={() => permissions.revoke(g)} />
        </Decision>
      ))}
      {gone.map((s) => (
        <Decision key={`${s.space}/${s.key}`} title={`${s.space} · configuração · ${s.key}`} scope={s.value}>
          <NotInstalled />
        </Decision>
      ))}
    </Box>
  );
}

const when = (ms: number) => `${shortDate(new Date(ms))} ${hm(new Date(ms))}`;

// Names only: a value never leaves the vault for this window.
function Secrets() {
  const all = permissions.secrets();
  if (all.length === 0) {
    return (
      <Box direction="column" gap={4}>
        <Label text="Nenhum segredo guardado" color="$textMuted" />
        <Label text="Senhas e tokens que os apps guardam pelo Tessela ficam no cofre do sistema e aparecem aqui pelo nome." size={11} color="$textFaint" wrap />
      </Box>
    );
  }
  return (
    <Box direction="column" gap={4}>
      {all.map((s) => (
        <Decision
          key={`${s.owner}/${s.name}`}
          title={`${s.owner} · ${s.name}`}
          scope={s.used ? `usado ${when(s.used)}${s.used_by && s.used_by !== s.owner ? ` por ${s.used_by}` : ""}` : `guardado ${when(s.created)}, nunca usado`}
        >
          {s.installed ? null : <NotInstalled />}
          <ActionButton label="Esquecer" onClick={() => permissions.forgetSecret(s)} />
        </Decision>
      ))}
    </Box>
  );
}

function Activity() {
  return (
    <Box direction="column" gap={2}>
      {permissions.trace().slice(0, 40).map((t) => (
        <Label
          key={`${t.id}`}
          size={11}
          color="$textMuted"
          text={[
            `${t.app} → ${t.provider}.${t.method}`,
            [t.permission && permissions.titleOf(t), t.scope].filter(Boolean).join(" "),
            permissions.decisionText(t.decision),
            t.waited > 0 ? `esperou ${(t.waited / 1000).toFixed(1)}s` : "",
          ].filter(Boolean).join(" · ")}
          wrap
        />
      ))}
    </Box>
  );
}

// A store is opened again each time it is needed: moving a broken one away is
// all it takes, with nothing to restart.
const moveAway = (file: string | null | undefined, lost: string) =>
  `O arquivo pode estar danificado${file ? `: ${file}` : ""}. Para recomeçar, mova-o para outro lugar; ${lost}`;

let lastLogged = "";

function Problems() {
  const p = permissions.problems();
  // Its own words, with the cause, are for the log. Once: this runs on every change.
  const details = [p.permissions, p.settings].filter(Boolean).join("; ");
  if (details !== lastLogged) {
    lastLogged = details;
    if (details) log(`broker stores: ${details}`);
  }
  const lines = [
    p.permissions ? `As decisões de permissão não puderam ser lidas, então todo pedido de um app está sendo negado sem perguntar. ${moveAway(p.permissionsFile, "as decisões guardadas nele se perdem.")}` : "",
    p.settings ? `As configurações não puderam ser lidas: os apps seguem nos valores padrão, e nada do que mudar aqui será salvo. ${moveAway(p.settingsFile, "o que estava configurado nele se perde.")}` : "",
    p.truncated ? "Há dados demais para mostrar: parte da atividade, das permissões ou das configurações ficou de fora." : "",
    ...(p.manifests ?? []).map((m) => `O app em ${m.path} não abre, porque não foi possível ler o manifesto dele. ${m.error}`),
  ].filter((l) => l !== "");
  if (lines.length === 0) return null;
  return (
    <Box direction="column" gap={6} padding={[10, 12]} radius={12} bg="$raised" border="$red">
      {lines.map((l) => <Label key={l} text={l} size={12} color="$textBright" wrap lines={6} maxWidth={530} />)}
    </Box>
  );
}

function NavItem(p: { id: string; title: string }) {
  return (
    <Box height={34} padding={[0, 12]} align="center" radius={10} bg={() => (page() === p.id ? "$raised" : "#00000000")} hoverBg="$hover" onClick={() => { refused.set(null); page.set(p.id); }}>
      <Label text={p.title} size={13} color="$text" />
    </Box>
  );
}

export default function SettingsWindow() {
  return (
    <Window title="Configurações" width={820} height={560} visible={open} onClose={() => open.set(false)}>
      <Box grow bg="$surface">
        <Box width={200} direction="column" gap={2} padding={12} bg="$sunken">
          {() => permissions.tabs().map((t) => <NavItem key={`${t.space}/${t.title}`} id={`${t.space}/${t.title}`} title={t.title} />)}
          <NavItem id="permissions" title="Permissões" />
          <NavItem id="activity" title="Atividade" />
          <NavItem id="secrets" title="Segredos" />
        </Box>
        <Box grow scroll direction="column" gap={14} padding={22}>
          {() => <Problems />}
          {() => {
            const shown = page();
            if (shown === "permissions") return <Permissions />;
            if (shown === "activity") return <Activity />;
            if (shown === "secrets") return <Secrets />;
            const tab = permissions.tabs().find((t) => `${t.space}/${t.title}` === shown);
            return tab ? <Settings tab={tab} /> : null;
          }}
        </Box>
      </Box>
    </Window>
  );
}
