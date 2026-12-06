//! JobSpecs: the list, one spec's page with its runs, program and revisions, and
//! the Run dialog built from its inputs.

mod list;
mod page;
pub mod run_dialog;

pub use list::SpecsPage;
pub use page::SpecPage;
pub use run_dialog::{RunDialog, RunEvent};
