//! Deep nesting must end in a compile error, never in a stack overflow,
//! which aborts the host process. Tests run on 2 MiB threads, smaller than
//! a main thread, so the deepest accepted file of each shape must compile
//! here.

use tessela_lang::{MAX_DEPTH, compile};

const COMPS: &[(&str, Option<&str>)] = &[("Column", None), ("Text", Some("text"))];

/// A shape of nesting: its name, and a file with it `n` levels deep.
type Shape = (&'static str, fn(usize) -> String);

fn shapes() -> Vec<Shape> {
    vec![
        ("parens", |n| {
            format!("val x = {}1{}", "(".repeat(n), ")".repeat(n))
        }),
        ("minus", |n| format!("val x = {}1", "- ".repeat(n))),
        ("not", |n| format!("val x = {}true", "! ".repeat(n))),
        ("sum", |n| format!("val x = 1{}", " + 1".repeat(n))),
        ("members", |n| {
            format!("val a = 1\nval x = a{}", ".b".repeat(n))
        }),
        ("calls", |n| {
            format!("fun f() = 1\nval x = f{}", "()".repeat(n))
        }),
        ("indexes", |n| {
            format!("val a = 1\nval x = a{}", "[0]".repeat(n))
        }),
        ("not-null", |n| {
            format!("val a = 1\nval x = a{}", "!!".repeat(n))
        }),
        ("lambdas", |n| {
            format!("val f = {}1{}", "{ ".repeat(n), " }".repeat(n))
        }),
        ("ifs", |n| {
            format!("fun f() {{\n{}log(1)\n}}", "if (true) ".repeat(n))
        }),
        ("fors", |n| {
            format!("fun f() {{\n{}log(i)\n}}", "for (i in 0..1) ".repeat(n))
        }),
        ("whiles", |n| {
            format!(
                "fun f() {{\n{}log(1){}\n}}",
                "while (false) { ".repeat(n),
                " }".repeat(n)
            )
        }),
        ("ui", |n| {
            format!(
                "export default {}Text(\"x\"){}",
                "Column {\n".repeat(n),
                "\n}".repeat(n)
            )
        }),
        ("args", |n| {
            format!("val x = {}1{}", "log(".repeat(n), ")".repeat(n))
        }),
        // `"${"${1}"}"`
        ("templates", |n| {
            format!("val x = {}1{}", "\"${".repeat(n), "}\"".repeat(n))
        }),
    ]
}

fn too_deep(src: &str) -> bool {
    match compile(src, COMPS) {
        Err(e) => e.message.contains("more than"),
        Ok(_) => false,
    }
}

#[test]
fn deep_input_is_an_error() {
    for (name, make) in shapes() {
        for n in [MAX_DEPTH + 1, 20_000] {
            assert!(too_deep(&make(n)), "{name} at {n} levels");
        }
    }
}

#[test]
fn the_deepest_accepted_file_compiles() {
    for (name, make) in shapes() {
        let mut n = MAX_DEPTH;
        while too_deep(&make(n)) {
            n -= 1;
        }
        assert!(n > MAX_DEPTH / 4, "{name}: only {n} levels accepted");
        if let Err(e) = compile(&make(n), COMPS) {
            panic!("{name} at {n} levels: {e}");
        }
    }
}

#[test]
fn the_original_repro() {
    let src = format!("val x = {}1{}", "(".repeat(100_000), ")".repeat(100_000));
    assert!(too_deep(&src));
}
