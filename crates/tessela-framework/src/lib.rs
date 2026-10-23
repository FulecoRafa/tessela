//! The runner behind a C ABI, so many apps share one copy of it: on macOS
//! `Tessela.framework` (packaging/macos), elsewhere `libtessela_framework.so`.
//! An app's executable only calls into it; packaging/macos/stub.c is one.
//!
//! Nothing Rust crosses the boundary, so the library and the executables
//! need not come from the same compiler. What has to stay compatible is
//! the project format (tessela.toml, the kit), as with the `tessela` binary.

use std::ffi::{CStr, c_char, c_int};

/// The version of the functions below; bumped when one changes its
/// signature or meaning. An executable checks it before calling anything
/// else and refuses a library it does not know.
pub const ABI_VERSION: u32 = 1;

#[unsafe(no_mangle)]
pub extern "C" fn tessela_abi_version() -> u32 {
    ABI_VERSION
}

/// Runs a tessela command line, as `main` gets it: `argv[0]` is the
/// program, the rest is what `tessela` takes (`run <project> ...`,
/// `devtools ...`). Returns the exit status.
///
/// # Safety
///
/// `argv` holds `argc` pointers to NUL-terminated strings.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tessela_main(argc: c_int, argv: *const *const c_char) -> c_int {
    let args = (1..argc.max(0) as usize).map(|i| {
        // SAFETY: the caller's contract.
        unsafe { CStr::from_ptr(*argv.add(i)) }.to_string_lossy().into_owned()
    });
    match tessela_cli::main(args) {
        Ok(()) => 0,
        Err(e) => {
            // What returning an error from `main` prints.
            eprintln!("Error: {e:?}");
            1
        }
    }
}
