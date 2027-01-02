use std::{collections::BTreeMap, sync::Arc, time::Duration};

use futures::StreamExt;
use hoku_core::{
    Environment, MANAGED_BY, OrgRole, Organization, Team,
    naming::{LABEL_MANAGED_BY, LABEL_ORGANIZATION, org_from_namespace, org_namespace},
    rbac::{CLUSTER_ROLE_ORG_MANAGER, CLUSTER_ROLE_ORG_MEMBER, RBAC_GROUP},
};
use k8s_openapi::api::{
    core::v1::Namespace,
    rbac::v1::{RoleBinding, RoleRef, Subject},
};
use kube::{
    Resource, ResourceExt,
    api::{Api, ListParams, ObjectMeta, Patch, PatchParams},
    runtime::{
        controller::{Action, Controller},
        reflector::ObjectRef,
        watcher,
    },
};
use tracing::{info, warn};

use crate::{
    controllers::apply_namespaced,
    ctx::{Ctx, FIELD_MANAGER},
    error::{Error, error_policy},
};

async fn reconcile(org: Arc<Organization>, ctx: Arc<Ctx>) -> Result<Action, Error> {
    let client = &ctx.client;
    let name = org.name_any();
    let ns = org_namespace(&name)?;
    let labels = BTreeMap::from([
        (LABEL_MANAGED_BY.to_owned(), MANAGED_BY.to_owned()),
        (LABEL_ORGANIZATION.to_owned(), name.clone()),
    ]);
    let namespace = Namespace {
        metadata: ObjectMeta {
            name: Some(ns.clone()),
            labels: Some(labels.clone()),
            owner_references: Some(vec![
                org.controller_owner_ref(&()).ok_or(Error::MissingName)?,
            ]),
            ..Default::default()
        },
        ..Default::default()
    };

    Api::<Namespace>::all(client.clone())
        .patch(
            &ns,
            &PatchParams::apply(FIELD_MANAGER).force(),
            &Patch::Apply(&namespace),
        )
        .await?;

    let subjects = |only_owners: bool| -> Vec<Subject> {
        org.spec
            .members
            .iter()
            .filter(|m| !only_owners || m.role == OrgRole::Owner)
            .map(|m| (&m.subject).into())
            .collect()
    };
    for (binding, role, subjects) in [
        ("hoku-org-owners", CLUSTER_ROLE_ORG_MANAGER, subjects(true)),
        ("hoku-org-members", CLUSTER_ROLE_ORG_MEMBER, subjects(false)),
    ] {
        let rb = RoleBinding {
            metadata: ObjectMeta {
                name: Some(binding.to_owned()),
                namespace: Some(ns.clone()),
                labels: Some(labels.clone()),
                ..Default::default()
            },
            role_ref: RoleRef {
                api_group: Some(RBAC_GROUP.to_owned()),
                kind: "ClusterRole".to_owned(),
                name: role.to_owned(),
            },
            subjects: Some(subjects),
        };

        apply_namespaced(client, &rb).await?;
    }

    let lp = ListParams::default();
    let teams = Api::<Team>::namespaced(client.clone(), &ns)
        .list(&lp)
        .await?
        .items
        .len();
    let envs = Api::<Environment>::namespaced(client.clone(), &ns)
        .list(&lp)
        .await?
        .items
        .len();
    let status = serde_json::json!({ "status": { "teams": teams, "environments": envs } });

    Api::<Organization>::all(client.clone())
        .patch_status(&name, &PatchParams::default(), &Patch::Merge(&status))
        .await?;

    Ok(Action::requeue(Duration::from_secs(300)))
}

fn org_of<K: ResourceExt>(obj: &K) -> Option<ObjectRef<Organization>> {
    let ns = obj.namespace()?;
    org_from_namespace(&ns).map(ObjectRef::new)
}

pub async fn run(ctx: Arc<Ctx>) {
    let client = ctx.client.clone();
    Controller::new(
        Api::<Organization>::all(client.clone()),
        watcher::Config::default(),
    )
    .owns(
        Api::<Namespace>::all(client.clone()),
        watcher::Config::default().labels(&format!("{LABEL_MANAGED_BY}={MANAGED_BY}")),
    )
    .watches(
        Api::<Team>::all(client.clone()),
        watcher::Config::default(),
        |t| org_of(&t),
    )
    .watches(
        Api::<Environment>::all(client),
        watcher::Config::default(),
        |e| org_of(&e),
    )
    .shutdown_on_signal()
    .run(reconcile, error_policy, ctx)
    .for_each(|res| async move {
        match res {
            Ok((obj, _)) => info!(org = %obj.name, "reconciled"),
            Err(e) => warn!(error = %e, "organization controller error"),
        }
    })
    .await;
}
