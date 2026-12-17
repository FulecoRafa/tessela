-- Editor types for Luau extensions, generated from the component schemas
-- (tessela-luau/src/types.rs; regenerate with
-- `TESSELA_BLESS=1 cargo test -p tessela-luau declarations`).
-- luau-lsp: --definitions=types/tessela.d.luau, plus the app's own file for
-- its modules and components (widgets/marathon.d.luau).

type Tone = "normal" | "muted" | "accent" | "warning" | "critical"
-- A prop value, or a function or signal the host re-reads when it changes.
type Bind<T> = T | (() -> T) | Signal<T>
type Node = { type: string }
-- A child: a node, text, nothing, a list, or a block (see `when`).
type Child = Node | string | number | false | nil | { Child } | (() -> any)
type Key = string | number
type TreeItem = {
	id: string,
	label: string,
	icon: string?,
	detail: string?,
	children: { TreeItem }?,
	branch: boolean?,
	open: boolean?,
}

export type Signal<T> = typeof(setmetatable({}, {} :: {
	__call: (any) -> T,
})) & {
	get: (self: any) -> T,
	peek: (self: any) -> T,
	set: (self: any, value: T) -> (),
	update: (self: any, fn: (T) -> T) -> (),
}

-- A declarative event handler: the host calls a module, no extension code runs.
export type Action = { ["$action"]: { module: string, func: string, args: any } }
type On<P> = ((P) -> ()) | Action

declare function signal<T>(initial: T): Signal<T>
-- Like `signal`, but the value survives hot reloads of this extension.
declare function persist<T>(key: string, initial: T): Signal<T>
-- A derived value; readers re-run only when the result changes.
declare function memo<T>(fn: () -> T): Signal<T>
declare function log(...: any): ()
-- A project file: "./x", "../x" or "@package/x" (x.luau, x.lua, x/init.luau).
-- Each file runs once; later calls return the same value.
declare function require(path: string): any

-- `yes` while `cond` holds, else `no`. A signal or function `cond` is
-- re-read when it changes. Inside a block, it also adds itself.
declare function when(cond: any, yes: Child?, no: Child?): Child
-- One child per item, `fn(item, index)` returning it or building a block.
-- Reactive when `list` is a signal or a function.
declare function each<T>(list: { T } | Signal<{ T }> | () -> { T }, fn: (T, number) -> any): Child

-- Components. A function child is a block: components built while it runs,
-- and not passed to another component, become children:
--   Column { gap = 4, function() Text "a"; if x() then Text "b" end end }
declare function Row(props: ((() -> any) | { key: Key?, gap: Bind<number>?, [number]: Child })?): Node
declare function Column(props: ((() -> any) | { key: Key?, gap: Bind<number>?, [number]: Child })?): Node
declare function Text(props: Bind<string> | { key: Key?, text: Bind<string>, tone: Bind<Tone>? }): Node
declare function Icon(props: Bind<string> | { key: Key?, name: Bind<string>, tone: Bind<Tone>? }): Node
declare function Pill(props: Bind<string> | { key: Key?, icon: Bind<string>?, label: Bind<string>, active: Bind<boolean>?, on_click: On<nil>?, on_press: On<nil>?, on_release: On<nil>?, on_scroll: On<{ delta: number }>? }): Node
declare function Button(props: Bind<string> | { key: Key?, label: Bind<string>, on_click: On<nil>?, on_press: On<nil>?, on_release: On<nil>?, on_scroll: On<{ delta: number }>? }): Node
declare function Progress(props: Bind<number> | { key: Key?, value: Bind<number>, label: Bind<string>? }): Node
declare function Spacer(props: ({ key: Key? })?): Node
declare function Box(props: ((() -> any) | { key: Key?, direction: Bind<"row" | "column">?, wrap: Bind<boolean>?, gap: Bind<number>?, padding: Bind<number | { number }>?, align: Bind<"start" | "center" | "end" | "stretch">?, justify: Bind<"start" | "center" | "end" | "between">?, width: Bind<number | string>?, height: Bind<number | string>?, minWidth: Bind<number>?, maxWidth: Bind<number>?, maxHeight: Bind<number>?, grow: Bind<boolean>?, bg: Bind<string>?, border: Bind<string>?, radius: Bind<number | { number }>?, opacity: Bind<number>?, hoverBg: Bind<string>?, hoverOpacity: Bind<number>?, tooltip: Bind<string>?, place: Bind<{ top: number?, right: number?, bottom: number?, left: number? }>?, scroll: Bind<boolean>?, on_click: On<nil>?, on_right_click: On<nil>?, on_middle_click: On<nil>?, on_scroll: On<{ delta: number }>?, drag: Bind<string | { string }>?, on_drag_start: On<nil>?, on_drag_end: On<{ dropped: boolean }>?, [number]: Child })?): Node
declare function Label(props: Bind<string> | { key: Key?, text: Bind<string>, color: Bind<string>?, size: Bind<number>?, weight: Bind<"normal" | "medium" | "semibold" | "bold">?, font: Bind<string>?, maxWidth: Bind<number>?, wrap: Bind<boolean>?, lines: Bind<number>? }): Node
declare function Image(props: Bind<string> | { key: Key?, src: Bind<string>, size: Bind<number>, opacity: Bind<number>?, radius: Bind<number | { number }>?, fit: Bind<"contain" | "cover">? }): Node
declare function Ring(props: Bind<number> | { key: Key?, value: Bind<number>, size: Bind<number>, thickness: Bind<number>?, color: Bind<string>?, track: Bind<string>?, [number]: Child }): Node
declare function Slider(props: Bind<number> | { key: Key?, value: Bind<number>, width: Bind<number | string>?, thickness: Bind<number>?, color: Bind<string>?, track: Bind<string>?, step: Bind<number>?, rate: Bind<number>?, at: Bind<number>?, wave: Bind<number>?, wavelength: Bind<number>?, speed: Bind<number>?, on_change: On<{ value: number }>?, on_commit: On<{ value: number }>? }): Node
declare function Popup(props: (() -> any) | { key: Key?, open: Bind<boolean>, width: Bind<number>, on_dismiss: On<nil>?, [number]: Child }): Node
declare function Input(props: Bind<string> | { key: Key?, value: Bind<string>, placeholder: Bind<string>?, size: Bind<number>?, color: Bind<string>?, autofocus: Bind<boolean>?, secret: Bind<boolean>?, on_change: On<{ value: string }>?, on_submit: On<{ value: string }>?, on_key: On<{ key: string, value: string }>? }): Node
declare function Surface(props: (() -> any) | { key: Key?, layer: Bind<"background" | "bottom" | "top" | "overlay">?, anchor: Bind<string>, width: Bind<number>?, height: Bind<number>?, margin: Bind<number | { number }>?, exclusive: Bind<number>?, visible: Bind<boolean>?, keyboard: Bind<"on-demand" | "exclusive">?, on_dismiss: On<nil>?, [number]: Child }): Node
declare function Window(props: (() -> any) | { key: Key?, title: Bind<string>, width: Bind<number>?, height: Bind<number>?, minWidth: Bind<number>?, minHeight: Bind<number>?, visible: Bind<boolean>?, on_close: On<nil>?, [number]: Child }): Node
declare function TextArea(props: Bind<string> | { key: Key?, value: Bind<string>, placeholder: Bind<string>?, size: Bind<number>?, color: Bind<string>?, autofocus: Bind<boolean>?, rows: Bind<number>?, on_change: On<{ value: string }>?, on_submit: On<{ value: string }>?, on_key: On<{ key: string, value: string }>? }): Node
declare function Markdown(props: Bind<string> | { key: Key?, source: Bind<string>, size: Bind<number>?, color: Bind<string>?, on_link: On<{ href: string }>? }): Node
declare function Tree(props: { key: Key?, items: Bind<{ TreeItem }>, selected: Bind<string>?, size: Bind<number>?, iconFont: Bind<string>?, autofocus: Bind<boolean>?, on_toggle: On<{ id: string, open: boolean }>?, on_select: On<{ id: string }>?, on_open: On<{ id: string }>? }): Node
