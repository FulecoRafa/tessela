//! Editor types for Luau extensions (`types/tessela.d.luau`), generated from
//! the component schemas so they cannot drift from what the host accepts.
//! The prelude part (signals, `require`, `when`, `each`) is written here by
//! hand; it changes only with `prelude.luau`.

use std::fmt::Write;

use tessela_core::view::{ComponentSpec, PropType, Vocabulary};

const HEADER: &str = r#"-- Editor types for Luau extensions, generated from the component schemas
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
"#;

/// Luau declarations for the prelude and every component in `vocab`.
pub fn declarations(vocab: &Vocabulary) -> String {
    let mut out = HEADER.to_string();
    for spec in vocab.guest_components() {
        component(&mut out, spec);
    }
    out
}

fn component(out: &mut String, spec: &ComponentSpec) {
    let mut fields = vec!["key: Key?".to_string()];
    for p in spec.props {
        let ty = match p.ty {
            PropType::Handler { payload } => format!("On<{}>", payload_type(payload)),
            ty => format!("Bind<{}>", luau_type(ty)),
        };
        let opt = if p.required { "" } else { "?" };
        fields.push(format!("{}: {ty}{opt}", field_name(p.name)));
    }
    if spec.children {
        fields.push("[number]: Child".into());
    }
    let mut forms = Vec::new();
    if let Some(short) = spec.shorthand {
        let p = spec.props.iter().find(|p| p.name == short);
        let ty = p.map_or("any".into(), |p| luau_type(p.ty));
        forms.push(format!("Bind<{ty}>"));
    } else if spec.children {
        forms.push("(() -> any)".into());
    }
    let all_optional = spec.props.iter().all(|p| !p.required);
    forms.push(format!("{{ {} }}", fields.join(", ")));
    let props = forms.join(" | ");
    let props = if all_optional && spec.shorthand.is_none() {
        format!("({props})?")
    } else {
        props
    };
    let _ = writeln!(out, "declare function {}(props: {props}): Node", spec.name);
}

fn luau_type(ty: PropType) -> String {
    match ty {
        PropType::String | PropType::Color => "string".into(),
        PropType::Number => "number".into(),
        PropType::Bool => "boolean".into(),
        PropType::Tone => "Tone".into(),
        PropType::Length => "number | string".into(),
        PropType::Sides | PropType::Radius => "number | { number }".into(),
        PropType::Place => {
            "{ top: number?, right: number?, bottom: number?, left: number? }".into()
        }
        PropType::Paths => "string | { string }".into(),
        PropType::Items => "{ TreeItem }".into(),
        PropType::Enum(options) => options
            .iter()
            .map(|o| format!("\"{o}\""))
            .collect::<Vec<_>>()
            .join(" | "),
        PropType::Handler { payload } => format!("On<{}>", payload_type(payload)),
    }
}

/// The schemas document event payloads TypeScript-style; Luau has `nil` for
/// `null` and no number literal types.
fn payload_type(payload: &str) -> String {
    payload.replace("null", "nil").replace("1 | -1", "number")
}

fn field_name(name: &str) -> String {
    if name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
        name.to_string()
    } else {
        format!("[\"{name}\"]")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The checked-in file matches the schemas. `TESSELA_BLESS=1` rewrites it.
    #[test]
    fn declarations_match_the_checked_in_file() {
        let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../../types/tessela.d.luau");
        let generated = declarations(&Vocabulary::default());
        if std::env::var_os("TESSELA_BLESS").is_some() {
            std::fs::write(path, &generated).unwrap();
        }
        let on_disk = std::fs::read_to_string(path).unwrap_or_default();
        assert!(
            on_disk == generated,
            "types/tessela.d.luau is stale: TESSELA_BLESS=1 cargo test -p tessela-luau declarations"
        );
    }

    #[test]
    fn every_component_is_declared_with_luau_types_only() {
        let d = declarations(&Vocabulary::default());
        for spec in Vocabulary::default().guest_components() {
            assert!(d.contains(&format!("declare function {}(", spec.name)), "{}", spec.name);
        }
        assert!(!d.contains("null"), "TypeScript null left in:\n{d}");
        assert!(d.contains("on_scroll: On<{ delta: number }>?"), "{d}");
        // A function type's return would swallow the union otherwise.
        assert!(d.contains("Column(props: ((() -> any) | {"), "{d}");
    }
}
