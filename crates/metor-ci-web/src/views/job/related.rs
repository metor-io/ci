//! The Related tab (D73): the job's neighbourhood of dependencies, dependents, parent and
//! children.

use gpui::{Context, IntoElement, Render, Window};
use metor_ci_types::JobId;

use crate::views::common::message;

/// The neighbourhood of one job.
pub struct RelatedView {
    anchor: JobId,
}

impl RelatedView {
    pub fn new(anchor: JobId, _cx: &mut Context<Self>) -> Self {
        Self { anchor }
    }
}

impl Render for RelatedView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        message(format!("Related jobs of #{}", self.anchor), cx)
    }
}
