//! The webhooks pages (plan 09 §2.7): the list and one webhook's detail.

mod detail;
mod list;

pub use detail::WebhookPage;
pub use list::WebhooksPage;

use gpui::{App, Div};
use metor_ci_types::{Object, Verify, Webhook};
use metor_gpui::StateTone;

use crate::views::common::tone_pill;

/// The verify mode as a short label.
pub(super) fn verify_label(v: &Verify) -> String {
    match v {
        Verify::None => "none".into(),
        Verify::Token { header } => format!("token · {header}"),
        Verify::HmacSha256 { header, .. } => format!("hmac-sha256 · {header}"),
        Verify::Github => "github".into(),
        Verify::Gitlab => "gitlab".into(),
    }
}

/// A pill for how deliveries are checked: a failure tone when anyone may trigger the webhook
/// or when it verifies but has no secret (so it rejects everything).
fn verify_pill(h: &Object<Webhook>, cx: &App) -> Div {
    match (&h.spec.verify, h.spec.secret_set_at) {
        (Verify::None, _) => tone_pill(StateTone::Failure, "open to anyone", cx),
        (v, None) => tone_pill(
            StateTone::Failure,
            format!("{} · no secret", verify_label(v)),
            cx,
        ),
        (v, Some(_)) => tone_pill(StateTone::Success, verify_label(v), cx),
    }
}
