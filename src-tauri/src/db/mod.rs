//! `db` in the app's package: everything `codeg-acp`'s `db` has, plus the
//! startup entry point `init_database`, which applies a pending backup restore
//! before it opens the database through `init_database_with_hooks` (the restore
//! reaches far above the database layer, so it cannot live in core).

pub use codeg_acp::db::*;

mod bootstrap;
pub use bootstrap::init_database;
