//! The job page and its tabs.

pub mod family;
pub mod gate;
pub mod graph;
pub mod header;
mod job_list;
pub mod log_view;
mod outputs;
mod page;
mod run;
pub mod tasks;
mod tests_tab;

pub use outputs::Cases;
pub use page::JobPage;
pub use tests_tab::{CaseRow, CaseRows};
