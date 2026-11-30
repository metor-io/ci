//! JobSpecs: the list, one spec's page with its runs, program and revisions, and
//! the Run dialog built from its inputs.

mod list;
mod page;
mod run;
mod run_dialog;

pub use list::SpecsPage;
pub use page::SpecPage;
pub use run::RunPage;
pub use run_dialog::{RunDialog, RunEvent};
