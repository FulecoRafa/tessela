//! What both graphical devtools (GPUI's `devtools_ui`, GTK's `devtools_gtk`)
//! compute without a toolkit: the Elements tree flattened into rows, tree
//! lookups, and console levels.

use std::collections::HashSet;

use serde_json::Value;

/// Records kept per list.
pub const KEEP: usize = 5000;

/// Props worth showing inline in a row.
pub const SUMMARY: &[&str] = &[
    "text",
    "label",
    "src",
    "name",
    "value",
    "tooltip",
    "placeholder",
];

/// One visible line of the Elements tree.
#[derive(Clone)]
pub struct Row {
    pub id: u64,
    pub depth: usize,
    pub kind: String,
    pub key: Option<String>,
    pub summary: Vec<(String, Value)>,
    pub handlers: Vec<String>,
    pub children: usize,
    pub expanded: bool,
    pub matched: bool,
}

/// A new tree arrived: expand the first levels of nodes never seen.
pub fn saw_tree(
    seen: &mut HashSet<(String, u64)>,
    expanded: &mut HashSet<(String, u64)>,
    surface: &str,
    tree: &Value,
) {
    fn walk(
        seen: &mut HashSet<(String, u64)>,
        expanded: &mut HashSet<(String, u64)>,
        surface: &str,
        v: &Value,
        depth: usize,
    ) {
        let Some(id) = v["id"].as_u64() else { return };
        let key = (surface.to_string(), id);
        if seen.insert(key.clone()) && depth < 4 {
            expanded.insert(key);
        }
        for c in v["children"].as_array().into_iter().flatten() {
            walk(seen, expanded, surface, c, depth + 1);
        }
    }
    walk(seen, expanded, surface, tree, 0);
}

/// Ids from the root to `id`, both included.
pub fn path_to(v: &Value, id: u64, out: &mut Vec<u64>) -> bool {
    let Some(me) = v["id"].as_u64() else {
        return false;
    };
    out.push(me);
    if me == id {
        return true;
    }
    for c in v["children"].as_array().into_iter().flatten() {
        if path_to(c, id, out) {
            return true;
        }
    }
    out.pop();
    false
}

pub fn find(v: &Value, id: u64) -> Option<&Value> {
    if v["id"].as_u64() == Some(id) {
        return Some(v);
    }
    v["children"]
        .as_array()
        .into_iter()
        .flatten()
        .find_map(|c| find(c, id))
}

/// `q` is lowercase: a kind, text in the props, or `#id`.
pub fn matches(v: &Value, q: &str) -> bool {
    !q.is_empty()
        && (v["kind"].as_str().unwrap_or("").to_lowercase().contains(q)
            || v["props"].to_string().to_lowercase().contains(q)
            || v["id"]
                .as_u64()
                .is_some_and(|id| q.trim_start_matches('#') == id.to_string()))
}

/// Flattens what is expanded into rows; with a search (`q`, lowercase), also
/// opens the way to every match.
pub fn rows(
    tree: &Value,
    surface: &str,
    q: &str,
    expanded: &mut HashSet<(String, u64)>,
) -> Vec<Row> {
    if !q.is_empty() {
        let mut open = vec![];
        fn collect(v: &Value, q: &str, path: &mut Vec<u64>, open: &mut Vec<u64>) {
            if matches(v, q) {
                open.extend(path.iter().copied());
            }
            let Some(id) = v["id"].as_u64() else { return };
            path.push(id);
            for c in v["children"].as_array().into_iter().flatten() {
                collect(c, q, path, open);
            }
            path.pop();
        }
        collect(tree, q, &mut vec![], &mut open);
        for id in open {
            expanded.insert((surface.to_string(), id));
        }
    }
    let mut rows = vec![];
    fn walk(
        v: &Value,
        depth: usize,
        surface: &str,
        q: &str,
        expanded: &HashSet<(String, u64)>,
        rows: &mut Vec<Row>,
    ) {
        let Some(id) = v["id"].as_u64() else { return };
        let props = v["props"].as_object();
        let mut summary = vec![];
        let mut handlers = vec![];
        for (k, val) in props.into_iter().flatten() {
            if let Some(h) = k.strip_prefix("on_") {
                handlers.push(h.to_string());
            } else if SUMMARY.contains(&k.as_str()) {
                summary.push((k.clone(), val.clone()));
            }
        }
        let children = v["childCount"].as_u64().unwrap_or(0) as usize;
        let open = expanded.contains(&(surface.to_string(), id));
        rows.push(Row {
            id,
            depth,
            kind: v["kind"].as_str().unwrap_or("?").to_string(),
            key: v["key"].as_str().map(String::from),
            summary,
            handlers,
            children,
            expanded: open,
            matched: matches(v, q),
        });
        if open {
            for c in v["children"].as_array().into_iter().flatten() {
                walk(c, depth + 1, surface, q, expanded, rows);
            }
        }
    }
    walk(tree, 0, surface, q, expanded, &mut rows);
    rows
}

/// The `'static` name of a known channel.
pub fn channel_name(c: &str) -> Option<&'static str> {
    crate::devtools::CHANNELS.iter().find(|n| **n == c).copied()
}

/// A console record's level, one of [`LEVELS`].
pub fn level(v: &Value) -> &'static str {
    match v["level"].as_str().unwrap_or("log") {
        "error" => "error",
        "warn" | "warning" => "warn",
        "info" => "info",
        "debug" | "trace" => "debug",
        _ => "log",
    }
}

pub const LEVELS: [&str; 5] = ["error", "warn", "info", "log", "debug"];

pub fn ellipsize(s: &str, max: usize) -> String {
    if s.chars().count() > max {
        format!("{}…", s.chars().take(max).collect::<String>())
    } else {
        s.to_string()
    }
}

/// Node bounds `[x, y, w, h]` as the node panel says them.
pub fn bounds_text(b: &Value) -> Option<String> {
    let n: Vec<f64> = b.as_array()?.iter().filter_map(Value::as_f64).collect();
    Some(format!(
        "{:.0} × {:.0} at ({:.0}, {:.0}) in its window",
        n.get(2).unwrap_or(&0.0),
        n.get(3).unwrap_or(&0.0),
        n.first().unwrap_or(&0.0),
        n.get(1).unwrap_or(&0.0)
    ))
}
