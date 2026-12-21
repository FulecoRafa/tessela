//! The devtools probe types live in `tessela_host::inspect`, shared with
//! every renderer; re-exported here for the shell and for old paths.

pub use tessela_host::inspect::{InspectCommand, InspectControl, Inspector, RenderProbe, WindowInfo};
