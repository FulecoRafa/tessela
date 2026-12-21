# @tessela/kit

What a bar, a launcher, a dock, a dashboard or any other app built on tessela
can share. It comes with tessela: a project imports it and declares nothing, and
its theme is the first one merged, under the project's own.

```tsx
import { AppTile } from "@tessela/kit/components/AppTile";
import * as apps from "@tessela/kit/data/apps";
```

## Rules

- Nothing here imports from `src/` (or from any app). Apps import the kit.
- Components take everything through props: data, sizes, callbacks. They
  read no module and no shared state, so any surface can use them.
- Widgets (`widgets/`) are the exception by design: self-contained pieces
  that read a module themselves (the tray reads `tray`).
- Sidecar templates (`sidecar/`) are whole widgets too: the runner gives
  one to a manifest's `[[widgets]]` that has a `template` and a `source`
  (docs/adr/0035), and it reads `provider:source`.
- Data (`data/`) wraps modules for reuse; every accessor is lazy, so an app
  only needs the capabilities of what it reads.
- Colors are theme tokens (`"$surface"`) from `theme.toml`.

## Contents

| | |
|---|---|
| `components/` | `Icon` (Phosphor glyphs; the font comes with the runner), `AppTile` (bar tile or labelled grid tile), `StatusIcon` (with badge), `Chip`, `Tag`, `Gauge`, `Clock`, `Divider`, `Menu` (dbusmenu-style, submenus), `Card` + `Level` (three sizes), `MediaPlayer` (cover, titles, player chips, a wavy progress line that moves in the renderer and seeks), `Workspaces`, `SearchField`, `ListRow`; for panels: `HangingPanel` (a surface hanging from a bar), `Toggle`, `ToggleCard`, `SectionTitle`, `Meter` + `LevelRow` (draggable level with icon and percent), `SelectRow`, `DisclosureRow` (row that opens in place), `ActionButton`, `RoundButton`, `NotificationCard` |
| `widgets/` | `Tray`: StatusNotifierItems with their menus (capability `tray`) |
| `sidecar/` | Templates for a sidecar's widgets, all reading `provider:source`: `count` (a number and what it counts), `list` (rows a click acts on), `progress`, `buttons` (the items as actions), `text`; `shared` is what they have in common, not a template |
| `data/` | `apps`: installed apps, search ranked by use, pins, launch, icon of a window class (`apps`, `apps:launch`, `state`); `tray` |
| `lib/` | `bind` (static-or-reactive props), `format` (pt-BR dates, durations, `shown` for names from outside), `glyphs` (Phosphor fill), `failure` (a call's error as a sentence for a person: whose refusal it was and what can be done) |
| `theme.toml` | dark (Ayu Mirage) and light tokens |
