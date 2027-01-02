use std::{sync::Arc, time::Duration};

use kube::{
    ResourceExt,
    runtime::{controller::Action, finalizer},
};
use tracing::warn;

use crate::ctx::Ctx;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("kubernetes API error: {0}")]
    Kube(#[from] kube::Error),
    #[error("serialization error: {0}")]
    Json(#[from] serde_json::Error),
    #[error(transparent)]
    Naming(#[from] hoku_core::NamingError),
    #[error("object has no namespace")]
    MissingNamespace,
    #[error("object has no name or uid")]
    MissingName,
    #[error("organization `{0}` not found")]
    OrganizationNotFound(String),
    #[error("finalizer error: {0}")]
    Finalizer(#[source] Box<finalizer::Error<Error>>),
    #[error("`{0}` is not an organization namespace (hoku-org-<org>)")]
    NotInOrgNamespace(String),
    #[error("namespace `{0}` already belongs to another team or isn't managed by hoku")]
    NamespaceConflict(String),
}

pub fn error_policy<K: ResourceExt>(obj: Arc<K>, err: &Error, _ctx: Arc<Ctx>) -> Action {
    warn!(object = %obj.name_any(), error = %err, "reconcile failed");
    Action::requeue(Duration::from_secs(15))
}
