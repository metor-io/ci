//! The dialogs that create and edit role bindings and identity providers, and set a provider's
//! client secret.
//!
//! Each is its own entity that renders as a [`Modal`](metor_gpui::Modal) and tells its owner when
//! it is done. The owner renders it as the last child of a `relative()` root.

mod binding;
mod provider;
mod secret;

use metor_ci_types::{IdentityProvider, IdentityProviderId, Object, ProviderKind};

pub use self::binding::BindingForm;
pub use self::provider::ProviderForm;
pub use self::secret::SecretForm;

/// An identity provider a binding can name.
#[derive(Clone, Debug)]
pub struct ProviderChoice {
    pub id: IdentityProviderId,
    pub name: String,
    /// GitHub providers take a login for a user subject.
    pub github: bool,
}

impl From<&Object<IdentityProvider>> for ProviderChoice {
    fn from(p: &Object<IdentityProvider>) -> Self {
        Self {
            id: p.id,
            name: p.name.clone(),
            github: matches!(p.spec.kind, ProviderKind::Github { .. }),
        }
    }
}

/// What a form tells its owner.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FormEvent {
    /// Saved; carries the object's name.
    Saved(String),
    Closed,
}
