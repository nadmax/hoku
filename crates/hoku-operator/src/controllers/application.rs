use std::{sync::Arc, time::Duration};

use futures::StreamExt;
use hoku_core::{
    Application, labels,
    naming::{LABEL_ENVIRONMENT, LABEL_ORGANIZATION, LABEL_TEAM},
};
use k8s_openapi::{
    api::{
        apps::v1::{Deployment, DeploymentSpec},
        core::v1::{
            Container, ContainerPort, EnvVar, Namespace, PodSpec, PodTemplateSpec, Service,
            ServicePort, ServiceSpec,
        },
    },
    apimachinery::pkg::{apis::meta::v1::LabelSelector, util::intstr::IntOrString},
};
use kube::{
    Resource, ResourceExt,
    api::{Api, ObjectMeta, Patch, PatchParams},
    runtime::{
        controller::{Action, Controller},
        watcher,
    },
};
use tracing::{info, warn};

use crate::{
    controllers::{apply_namespaced, delete_owned_service},
    ctx::Ctx,
    error::{Error, error_policy},
};

async fn reconcile(app: Arc<Application>, ctx: Arc<Ctx>) -> Result<Action, Error> {
    let client = &ctx.client;
    let ns = app.namespace().ok_or(Error::MissingNamespace)?;
    let name = app.name_any();
    let ns_labels = Api::<Namespace>::all(client.clone())
        .get(&ns)
        .await?
        .metadata
        .labels
        .unwrap_or_default();
    let Some(team) = ns_labels.get(LABEL_TEAM).cloned() else {
        warn!(app = %name, namespace = %ns, "namespace is not managed by hoku, skipping");
        return Ok(Action::await_change());
    };
    let labels = labels(&name);
    let owner = app.controller_owner_ref(&()).ok_or(Error::MissingName)?;
    let meta = ObjectMeta {
        name: Some(name.clone()),
        namespace: Some(ns.clone()),
        labels: Some(labels.clone()),
        owner_references: Some(vec![owner]),
        ..Default::default()
    };
    let container = Container {
        name: name.clone(),
        image: Some(app.spec.image.clone()),
        ports: app.spec.port.map(|p| {
            vec![ContainerPort {
                container_port: p,
                ..Default::default()
            }]
        }),
        env: Some(
            app.spec
                .env
                .iter()
                .map(|(k, v)| EnvVar {
                    name: k.clone(),
                    value: Some(v.clone()),
                    ..Default::default()
                })
                .collect(),
        ),
        ..Default::default()
    };
    let deployment = Deployment {
        metadata: meta.clone(),
        spec: DeploymentSpec {
            replicas: Some(app.spec.replicas),
            selector: LabelSelector {
                match_labels: Some(labels.clone()),
                ..Default::default()
            },
            template: PodTemplateSpec {
                metadata: Some(ObjectMeta {
                    labels: Some(labels.clone()),
                    ..Default::default()
                }),
                spec: Some(PodSpec {
                    containers: vec![container],
                    ..Default::default()
                }),
            },
            ..Default::default()
        },
        ..Default::default()
    };
    let deployed = apply_namespaced(client, &deployment).await?;
    if let Some(port) = app.spec.port {
        let service = Service {
            metadata: meta,
            spec: Some(ServiceSpec {
                selector: Some(labels),
                ports: Some(vec![ServicePort {
                    port,
                    target_port: Some(IntOrString::Int(port)),
                    ..Default::default()
                }]),
                ..Default::default()
            }),
            ..Default::default()
        };
        apply_namespaced(client, &service).await?;
    } else {
        let app_uid = app.uid().ok_or(Error::MissingName)?;
        delete_owned_service::<Service>(client, &ns, &name, &app_uid).await?;
    }

    let ready = deployed.status.and_then(|s| s.ready_replicas).unwrap_or(0);
    let status = serde_json::json!({
        "status": {
            "readyReplicas": ready,
            "organization": ns_labels.get(LABEL_ORGANIZATION),
            "team": team,
            "environment": ns_labels.get(LABEL_ENVIRONMENT),
        }
    });

    Api::<Application>::namespaced(client.clone(), &ns)
        .patch_status(&name, &PatchParams::default(), &Patch::Merge(&status))
        .await?;

    Ok(Action::requeue(Duration::from_secs(300)))
}

pub async fn run(ctx: Arc<Ctx>) {
    let client = ctx.client.clone();
    Controller::new(
        Api::<Application>::all(client.clone()),
        watcher::Config::default(),
    )
    .owns(
        Api::<Deployment>::all(client.clone()),
        watcher::Config::default(),
    )
    .owns(Api::<Service>::all(client), watcher::Config::default())
    .shutdown_on_signal()
    .run(reconcile, error_policy, ctx)
    .for_each(|res| async move {
        match res {
            Ok((obj, _)) => info!(app = %obj.name, "reconciled"),
            Err(e) => warn!(error = %e, "application controller error"),
        }
    })
    .await;
}
