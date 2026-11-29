//! Result types for `identity-provider`, `role-binding` and `session` commands, and their three
//! renderings.

use std::io::{self, Write};

use metor_ci_types::api::{LoginAttempt, LoginOutcome, Session};
use metor_ci_types::{
    Grant, GrantResolution, IdentityProvider, IdentityProviderId, MatchOutcome, Object,
    ProviderKind, RoleBinding, Subject,
};

use super::{Printer, Render, dash, write_table};
use crate::style::{self, ACCENT, DIM, ERR, MUTED, OK, WARN};

/// The result of `identity-provider list`.
pub struct ProviderList(pub Vec<Object<IdentityProvider>>);
/// The result of `identity-provider get` and writes, with the URL to register.
pub struct ProviderView {
    pub provider: Object<IdentityProvider>,
    /// `None` when the server has no `public_url`.
    pub callback_url: Option<String>,
}
/// The result of `role-binding list`, with provider names for display.
pub struct BindingList {
    pub items: Vec<Object<RoleBinding>>,
    pub providers: Vec<(IdentityProviderId, String)>,
}
/// The result of `role-binding get` and writes.
pub struct BindingView {
    pub binding: Object<RoleBinding>,
    pub providers: Vec<(IdentityProviderId, String)>,
}
/// The result of `session list`.
pub struct SessionListOut(pub Vec<Session>);
/// The result of `identity-provider attempts`.
pub struct AttemptListOut(pub Vec<LoginAttempt>);
/// The result of `role-binding test`.
pub struct ResolutionOut(pub GrantResolution);

/// A grant in one line: `admin + update queue "bench-*"`, or `nothing`.
pub fn grant_summary(g: &Grant) -> String {
    let mut parts: Vec<String> = g.role.iter().map(|r| r.as_str().to_string()).collect();
    parts.extend(g.rights.iter().map(ToString::to_string));
    if parts.is_empty() {
        return "nothing".into();
    }
    parts.join(" + ")
}

fn subject_label(s: &Subject) -> String {
    match s {
        Subject::User {
            id,
            login: Some(login),
        } => format!("user {login} ({id})"),
        Subject::User { id, .. } => format!("user {id}"),
        Subject::Email { email } => format!("email {email}"),
        Subject::Group { id } => format!("group {id}"),
    }
}

fn kind_detail(k: &ProviderKind) -> String {
    match k {
        ProviderKind::Oidc { issuer, .. } => format!("oidc {issuer}"),
        ProviderKind::Entra { tenant, .. } => format!("entra tenant {tenant}"),
        ProviderKind::Github { api_url } => {
            format!("github {}", api_url.as_deref().unwrap_or("github.com"))
        }
    }
}

fn provider_name(providers: &[(IdentityProviderId, String)], b: &RoleBinding) -> String {
    match &b.provider {
        metor_ci_types::api::Ref::Id(id) => providers
            .iter()
            .find(|(p, _)| p == id)
            .map_or_else(|| format!("#{id}"), |(_, n)| n.clone()),
        metor_ci_types::api::Ref::Name(n) => n.clone(),
    }
}

fn provider_row_raw(p: &Object<IdentityProvider>) -> String {
    format!(
        "{}\t{}\t{}\t{}\t{}",
        p.id,
        p.name,
        p.spec.kind.as_str(),
        p.spec.enabled,
        p.spec.secret_set_at.is_some()
    )
}

impl Render for ProviderList {
    type Json = [Object<IdentityProvider>];
    fn json(&self) -> &Self::Json {
        &self.0
    }

    fn pretty(&self, p: &Printer, w: &mut dyn Write) -> io::Result<()> {
        if self.0.is_empty() {
            return writeln!(w, "{}", p.paint_out(DIM, "no identity providers yet"));
        }
        let mut t = p.table(&["ID", "NAME", "KIND", "BUTTON", "STATUS"]);
        for x in &self.0 {
            let status = match (x.spec.enabled, x.spec.secret_set_at.is_some()) {
                (false, _) => p.paint_out(DIM, "disabled"),
                (true, false) => p.paint_out(ERR, "no secret"),
                (true, true) => p.paint_out(OK, "enabled"),
            };
            t.add_row(vec![
                p.paint_out(ACCENT, format!("#{}", x.id)),
                x.name.clone(),
                x.spec.kind.as_str().into(),
                x.spec.display_name.clone(),
                status,
            ]);
        }
        write_table(w, &t)
    }

    fn raw(&self, w: &mut dyn Write) -> io::Result<()> {
        for x in &self.0 {
            writeln!(w, "{}", provider_row_raw(x))?;
        }
        Ok(())
    }
}

impl Render for ProviderView {
    type Json = Object<IdentityProvider>;
    fn json(&self) -> &Self::Json {
        &self.provider
    }

    fn pretty(&self, p: &Printer, w: &mut dyn Write) -> io::Result<()> {
        let x = &self.provider;
        writeln!(
            w,
            "{}  {}",
            p.paint_out(ACCENT, format!("#{}", x.id)),
            x.name
        )?;
        let field = |w: &mut dyn Write, k: &str, v: String| {
            writeln!(w, "  {}  {v}", p.paint_out(MUTED, format!("{k:<14}")))
        };
        field(w, "kind", kind_detail(&x.spec.kind))?;
        field(w, "button", x.spec.display_name.clone())?;
        field(w, "client id", x.spec.client_id.clone())?;
        field(
            w,
            "secret",
            match x.spec.secret_set_at {
                Some(t) => format!("set {} ago", style::age(p.now, t)),
                None => p.paint_out(ERR, "not set"),
            },
        )?;
        field(
            w,
            "enabled",
            if x.spec.enabled {
                "yes".into()
            } else {
                p.paint_out(WARN, "no")
            },
        )?;
        field(
            w,
            "default grant",
            x.spec
                .default_grant
                .as_ref()
                .map_or("—".into(), grant_summary),
        )?;
        if !x.spec.extra_scopes.is_empty() {
            field(w, "extra scopes", x.spec.extra_scopes.join(" "))?;
        }
        field(
            w,
            "callback url",
            self.callback_url
                .clone()
                .unwrap_or_else(|| p.paint_out(WARN, "set [server] public_url first")),
        )?;
        field(w, "version", x.version.to_string())
    }

    fn raw(&self, w: &mut dyn Write) -> io::Result<()> {
        writeln!(
            w,
            "{}\t{}",
            provider_row_raw(&self.provider),
            dash(self.callback_url.as_ref())
        )
    }
}

fn binding_row_raw(b: &Object<RoleBinding>, provider: &str) -> String {
    format!(
        "{}\t{}\t{provider}\t{}\t{}",
        b.id,
        b.name,
        subject_label(&b.spec.subject),
        grant_summary(&b.spec.grant)
    )
}

impl Render for BindingList {
    type Json = [Object<RoleBinding>];
    fn json(&self) -> &Self::Json {
        &self.items
    }

    fn pretty(&self, p: &Printer, w: &mut dyn Write) -> io::Result<()> {
        if self.items.is_empty() {
            return writeln!(w, "{}", p.paint_out(DIM, "no role bindings yet"));
        }
        let mut t = p.table(&["ID", "NAME", "PROVIDER", "SUBJECT", "GRANTS", "WHEN"]);
        for b in &self.items {
            t.add_row(vec![
                p.paint_out(ACCENT, format!("#{}", b.id)),
                b.name.clone(),
                provider_name(&self.providers, &b.spec),
                subject_label(&b.spec.subject),
                grant_summary(&b.spec.grant),
                b.spec.when.clone().unwrap_or_else(|| "—".into()),
            ]);
        }
        write_table(w, &t)
    }

    fn raw(&self, w: &mut dyn Write) -> io::Result<()> {
        for b in &self.items {
            let provider = provider_name(&self.providers, &b.spec);
            writeln!(w, "{}", binding_row_raw(b, &provider))?;
        }
        Ok(())
    }
}

impl Render for BindingView {
    type Json = Object<RoleBinding>;
    fn json(&self) -> &Self::Json {
        &self.binding
    }

    fn pretty(&self, p: &Printer, w: &mut dyn Write) -> io::Result<()> {
        let b = &self.binding;
        writeln!(
            w,
            "{}  {}",
            p.paint_out(ACCENT, format!("#{}", b.id)),
            b.name
        )?;
        let field = |w: &mut dyn Write, k: &str, v: String| {
            writeln!(w, "  {}  {v}", p.paint_out(MUTED, format!("{k:<10}")))
        };
        field(w, "provider", provider_name(&self.providers, &b.spec))?;
        field(w, "subject", subject_label(&b.spec.subject))?;
        field(w, "when", b.spec.when.clone().unwrap_or_else(|| "—".into()))?;
        field(w, "grants", grant_summary(&b.spec.grant))?;
        if let Some(d) = &b.spec.description {
            field(w, "about", d.clone())?;
        }
        field(w, "version", b.version.to_string())
    }

    fn raw(&self, w: &mut dyn Write) -> io::Result<()> {
        let provider = provider_name(&self.providers, &self.binding.spec);
        writeln!(w, "{}", binding_row_raw(&self.binding, &provider))
    }
}

fn session_state(p: &Printer, s: &Session) -> String {
    match (s.revoked_at, s.expires_at > p.now) {
        (Some(_), _) => p.paint_out(DIM, "revoked"),
        (None, false) => p.paint_out(DIM, "expired"),
        (None, true) => p.paint_out(OK, format!("{} left", style::age(s.expires_at, p.now))),
    }
}

impl Render for SessionListOut {
    type Json = [Session];
    fn json(&self) -> &Self::Json {
        &self.0
    }

    fn pretty(&self, p: &Printer, w: &mut dyn Write) -> io::Result<()> {
        if self.0.is_empty() {
            return writeln!(w, "{}", p.paint_out(DIM, "no sessions"));
        }
        let mut t = p.table(&["ID", "WHO", "PROVIDER", "GRANTS", "SIGNED IN", "STATE"]);
        for s in &self.0 {
            t.add_row(vec![
                p.paint_out(ACCENT, s.id.to_string()),
                s.name.clone(),
                s.provider.clone(),
                grant_summary(&s.grant),
                format!("{} ago", style::age(p.now, s.created_at)),
                session_state(p, s),
            ]);
        }
        write_table(w, &t)
    }

    fn raw(&self, w: &mut dyn Write) -> io::Result<()> {
        for s in &self.0 {
            writeln!(
                w,
                "{}\t{}\t{}\t{}\t{}\t{}",
                s.id,
                s.provider,
                s.subject,
                s.name,
                style::ts(s.expires_at),
                s.revoked_at.is_some()
            )?;
        }
        Ok(())
    }
}

fn outcome_label(o: &LoginOutcome) -> String {
    match o {
        LoginOutcome::Pending => "pending".into(),
        LoginOutcome::SignedIn => "signed in".into(),
        LoginOutcome::NoAccess => "no access".into(),
        LoginOutcome::ExceedsDelegation => "above the certificate's cap".into(),
        LoginOutcome::Failed { code, message } => format!("failed {code}: {message}"),
    }
}

impl Render for AttemptListOut {
    type Json = [LoginAttempt];
    fn json(&self) -> &Self::Json {
        &self.0
    }

    fn pretty(&self, p: &Printer, w: &mut dyn Write) -> io::Result<()> {
        if self.0.is_empty() {
            return writeln!(w, "{}", p.paint_out(DIM, "no sign-ins yet"));
        }
        let mut t = p.table(&["ID", "WHEN", "WHO", "OUTCOME", "GROUPS"]);
        for a in &self.0 {
            let style = match a.outcome {
                LoginOutcome::SignedIn => OK,
                LoginOutcome::Pending => DIM,
                _ => ERR,
            };
            let who = match (&a.name, &a.subject) {
                (Some(n), Some(s)) => format!("{n} ({s})"),
                (None, Some(s)) => s.clone(),
                _ => "—".into(),
            };
            t.add_row(vec![
                p.paint_out(ACCENT, a.id.to_string()),
                format!("{} ago", style::age(p.now, a.at)),
                who,
                p.paint_out(style, outcome_label(&a.outcome)),
                a.groups.join(", "),
            ]);
        }
        write_table(w, &t)
    }

    fn raw(&self, w: &mut dyn Write) -> io::Result<()> {
        for a in &self.0 {
            let kind = serde_json::to_value(&a.outcome)
                .ok()
                .and_then(|v| v["kind"].as_str().map(str::to_string))
                .unwrap_or_default();
            writeln!(
                w,
                "{}\t{}\t{kind}\t{}\t{}",
                a.id,
                style::ts(a.at),
                dash(a.subject.as_ref()),
                a.groups.join(",")
            )?;
        }
        Ok(())
    }
}

impl Render for ResolutionOut {
    type Json = GrantResolution;
    fn json(&self) -> &Self::Json {
        &self.0
    }

    fn pretty(&self, p: &Printer, w: &mut dyn Write) -> io::Result<()> {
        let r = &self.0;
        if r.default_applied {
            writeln!(w, " {} the provider's default grant", p.paint_out(OK, "✓"))?;
        }
        for m in &r.matches {
            let (mark, why) = match &m.outcome {
                MatchOutcome::Matched => (p.paint_out(OK, "✓"), "matches".to_string()),
                MatchOutcome::SubjectMismatch => {
                    (p.paint_out(DIM, "·"), "subject doesn't match".into())
                }
                MatchOutcome::WhenFalse => (p.paint_out(DIM, "·"), "`when` is false".into()),
                MatchOutcome::WhenError { message } => {
                    (p.paint_out(ERR, "✗"), format!("`when` failed: {message}"))
                }
            };
            writeln!(w, " {mark} {} {}", m.name, p.paint_out(MUTED, why))?;
        }
        let grant = if r.grant.is_empty() {
            p.paint_out(ERR, "nothing: sign-in would be refused")
        } else {
            grant_summary(&r.grant)
        };
        writeln!(w, "\n  {}  {grant}", p.paint_out(MUTED, "grants"))
    }

    fn raw(&self, w: &mut dyn Write) -> io::Result<()> {
        writeln!(w, "{}", grant_summary(&self.0.grant))
    }
}
