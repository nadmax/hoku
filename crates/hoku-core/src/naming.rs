use std::collections::BTreeMap;

use crate::MANAGED_BY;

pub const LABEL_NAME: &str = "app.kubernetes.io/name";
pub const LABEL_MANAGED_BY: &str = "app.kubernetes.io/managed-by";
pub const LABEL_ORGANIZATION: &str = "hoku.dev/organization";
pub const LABEL_TEAM: &str = "hoku.dev/team";
pub const LABEL_ENVIRONMENT: &str = "hoku.dev/environment";
pub const NAMESPACE_SEPARATOR: &str = "--";
pub const ORG_NAMESPACE_PREFIX: &str = "hoku-org-";

const MAX_DNS_LABEL: usize = 63;

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum NamingError {
    #[error(
        "`{0}` is not a valid DNS-1123 label (lowercase alphanumerics and '-', must start and end alphanumeric)"
    )]
    InvalidLabel(String),
    #[error("namespace `{0}` is {1} characters long, the maximum is 63")]
    TooLong(String, usize),
    #[error("namespace `{0}` is reserved for hoku")]
    Reserved(String),
    #[error("`{0}` must not contain `--`, which separates the parts of a namespace name")]
    ContainsSeparator(String),
}

pub fn validate_dns_label(s: &str) -> Result<(), NamingError> {
    let bytes = s.as_bytes();
    let ok = !bytes.is_empty()
        && bytes.len() <= MAX_DNS_LABEL
        && bytes
            .iter()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'-')
        && bytes[0].is_ascii_alphanumeric()
        && bytes[bytes.len() - 1].is_ascii_alphanumeric();
    if ok {
        Ok(())
    } else {
        Err(NamingError::InvalidLabel(s.to_owned()))
    }
}

pub fn validate_name(s: &str) -> Result<(), NamingError> {
    validate_dns_label(s)?;
    if s.contains(NAMESPACE_SEPARATOR) {
        return Err(NamingError::ContainsSeparator(s.to_owned()));
    }

    Ok(())
}

pub fn namespace_for(org: &str, team: &str, env: &str) -> Result<String, NamingError> {
    for part in [org, team, env] {
        validate_name(part)?;
    }

    let ns = [org, team, env].join(NAMESPACE_SEPARATOR);
    if ns.len() > MAX_DNS_LABEL {
        let len = ns.len();

        return Err(NamingError::TooLong(ns, len));
    }
    if ns.starts_with(ORG_NAMESPACE_PREFIX) {
        return Err(NamingError::Reserved(ns));
    }

    Ok(ns)
}

pub fn labels(app_name: &str) -> BTreeMap<String, String> {
    BTreeMap::from([
        (LABEL_NAME.to_owned(), app_name.to_owned()),
        (LABEL_MANAGED_BY.to_owned(), MANAGED_BY.to_owned()),
    ])
}

pub fn tenant_labels(org: &str, team: &str, env: &str) -> BTreeMap<String, String> {
    BTreeMap::from([
        (LABEL_MANAGED_BY.to_owned(), MANAGED_BY.to_owned()),
        (LABEL_ORGANIZATION.to_owned(), org.to_owned()),
        (LABEL_TEAM.to_owned(), team.to_owned()),
        (LABEL_ENVIRONMENT.to_owned(), env.to_owned()),
    ])
}

pub fn org_namespace(org: &str) -> Result<String, NamingError> {
    validate_name(org)?;
    let ns = format!("{ORG_NAMESPACE_PREFIX}{org}");
    if ns.len() > MAX_DNS_LABEL {
        let len = ns.len();
        return Err(NamingError::TooLong(ns, len));
    }

    Ok(ns)
}

pub fn org_from_namespace(ns: &str) -> Option<&str> {
    ns.strip_prefix(ORG_NAMESPACE_PREFIX)
        .filter(|o| !o.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_namespace() {
        assert_eq!(
            namespace_for("acme", "payments", "prod").unwrap(),
            "acme--payments--prod"
        );
    }

    #[test]
    fn rejects_invalid_parts() {
        for bad in ["", "Acme", "-acme", "acme-", "ac_me", "ac.me"] {
            assert!(namespace_for(bad, "t", "e").is_err(), "{bad:?} accepted");
        }
    }

    #[test]
    fn rejects_too_long() {
        let org = "a".repeat(30);
        let team = "b".repeat(30);

        assert!(matches!(
            namespace_for(&org, &team, "prod"),
            Err(NamingError::TooLong(_, 68))
        ));
    }

    #[test]
    fn namespaces_are_unambiguous() {
        for (a, b) in [
            (("acme", "pay", "eu-dev"), ("acme", "pay-eu", "dev")),
            (("acme", "x-y", "dev"), ("acme-x", "y", "dev")),
        ] {
            assert_ne!(
                namespace_for(a.0, a.1, a.2).unwrap(),
                namespace_for(b.0, b.1, b.2).unwrap()
            );
        }
    }

    #[test]
    fn rejects_separator_in_names() {
        let err = NamingError::ContainsSeparator("a--b".into());

        assert_eq!(namespace_for("a--b", "t", "e"), Err(err));
        assert!(org_namespace("a--b").is_err());
        assert!(namespace_for("acme", "data-platform", "dev").is_ok());
    }

    #[test]
    fn org_prefix_is_reserved() {
        assert!(matches!(
            namespace_for("hoku-org-acme", "t", "e"),
            Err(NamingError::Reserved(_))
        ));
    }
}
