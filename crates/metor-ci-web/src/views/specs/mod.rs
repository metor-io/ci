//! JobSpecs (plan 14 §6): the list, one spec's page with its runs, program and revisions, and
//! the Run dialog built from its inputs (D142, D143).

mod list;
mod page;
mod run;
mod run_dialog;

pub use list::SpecsPage;
pub use page::SpecPage;
pub use run::RunPage;
pub use run_dialog::{RunDialog, RunEvent};
