use std::{collections::BTreeMap, sync::Arc, time::Duration};

use futures::StreamExt;
use hoku_core::{
    Environment, MANAGED_BY, Organization, Quota, Team, namespace_for,
    naming::{
        LABEL_ENVIRONMENT, LABEL_MANAGED_BY, LABEL_ORGANIZATION, LABEL_TEAM, org_from_namespace,
        org_namespace, tenant_labels,
    },
    rbac::{
        CLUSTER_ROLE_ADMIN, CLUSTER_ROLE_DEVELOPER, CLUSTER_ROLE_ORG_MEMBER, CLUSTER_ROLE_VIEWER,
        RBAC_GROUP,
    },
};
use k8s_openapi::{
    api::{
        core::v1::{
            LimitRange, LimitRangeItem, LimitRangeSpec, Namespace, ResourceQuota, ResourceQuotaSpec,
        },
        networking::v1::{
            NetworkPolicy, NetworkPolicyIngressRule, NetworkPolicyPeer, NetworkPolicySpec,
        },
        rbac::v1::{RoleBinding, RoleRef, Subject},
    },
    apimachinery::pkg::{api::resource::Quantity, apis::meta::v1::LabelSelector},
};
use kube::{
    Resource, ResourceExt,
    api::{Api, DeleteParams, ListParams, ObjectMeta, Patch, PatchParams},
    runtime::{
        controller::{Action, Controller},
        finalizer,
        reflector::{ObjectRef, Store},
        watcher,
    },
};
use tracing::{info, warn};

use crate::{
    controllers::{apply_namespaced, delete_namespaced},
    ctx::{Ctx, FIELD_MANAGER},
    error::{Error, error_policy},
};

const HOKU_OBJECT: &str = "hoku";
const INGRESS_LABEL: &str = "hoku.dev/ingress";
const ALL_ROLES: [&str; 3] = [
    CLUSTER_ROLE_ADMIN,
    CLUSTER_ROLE_DEVELOPER,
    CLUSTER_ROLE_VIEWER,
];
const TEAM_FINALIZER: &str = "hoku.dev/team-namespaces";

#[derive(Debug)]
pub struct Desired {
    pub environment: String,
    pub namespace: Namespace,
    pub quota: Option<ResourceQuota>,
    pub limits: Option<LimitRange>,
    pub bindings: Vec<RoleBinding>,
    pub network_policy: NetworkPolicy,
}

fn quota_hard(q: &Quota) -> BTreeMap<String, Quantity> {
    let mut hard = BTreeMap::new();
    if let Some(cpu) = &q.cpu {
        hard.insert("limits.cpu".to_owned(), cpu.clone());
    }
    if let Some(mem) = &q.memory {
        hard.insert("limits.memory".to_owned(), mem.clone());
    }
    if let Some(pods) = q.pods {
        hard.insert("pods".to_owned(), Quantity(pods.to_string()));
    }

    hard
}

pub fn desired(
    team: &Team,
    org: &Organization,
    envs: &[Environment],
) -> Result<Vec<Desired>, Error> {
    let team_name = team.name_any();
    let org_name = org.name_any();
    let owner = org.owner_ref(&()).ok_or(Error::MissingName)?;

    envs.iter()
        .map(|env| {
            let env_name = env.name_any();
            let ns = namespace_for(&org_name, &team_name, &env_name)?;
            let labels = tenant_labels(&org_name, &team_name, &env_name);
            let meta = |name: &str| ObjectMeta {
                name: Some(name.to_owned()),
                namespace: Some(ns.clone()),
                labels: Some(labels.clone()),
                ..Default::default()
            };

            let namespace = Namespace {
                metadata: ObjectMeta {
                    name: Some(ns.clone()),
                    labels: Some(labels.clone()),
                    owner_references: Some(vec![owner.clone()]),
                    ..Default::default()
                },
                ..Default::default()
            };

            let quota = env
                .spec
                .quota
                .as_ref()
                .map(quota_hard)
                .filter(|h| !h.is_empty())
                .map(|hard| ResourceQuota {
                    metadata: meta(HOKU_OBJECT),
                    spec: Some(ResourceQuotaSpec {
                        hard: Some(hard),
                        ..Default::default()
                    }),
                    ..Default::default()
                });

            let limits = env
                .spec
                .default_limits
                .as_ref()
                .map(|l| {
                    [("cpu", &l.cpu), ("memory", &l.memory)]
                        .into_iter()
                        .filter_map(|(k, v)| v.clone().map(|v| (k.to_owned(), v)))
                        .collect::<BTreeMap<_, _>>()
                })
                .filter(|d| !d.is_empty())
                .map(|d| LimitRange {
                    metadata: meta(HOKU_OBJECT),
                    spec: Some(LimitRangeSpec {
                        limits: vec![LimitRangeItem {
                            type_: "Container".to_owned(),
                            default: Some(d.clone()),
                            default_request: Some(d),
                            ..Default::default()
                        }],
                    }),
                });

            let mut subjects: BTreeMap<&str, Vec<Subject>> =
                ALL_ROLES.iter().map(|r| (*r, Vec::new())).collect();
            for m in &team.spec.members {
                let role = m.role.cluster_role(env.spec.protected);

                subjects.entry(role).or_default().push((&m.subject).into());
            }
            for m in &org.spec.members {
                if let Some(role) = m.role.cluster_role() {
                    subjects.entry(role).or_default().push((&m.subject).into());
                }
            }
            let bindings = subjects
                .into_iter()
                .map(|(role, subjects)| RoleBinding {
                    metadata: meta(role),
                    role_ref: RoleRef {
                        api_group: Some(RBAC_GROUP.to_owned()),
                        kind: "ClusterRole".to_owned(),
                        name: role.to_owned(),
                    },
                    subjects: Some(subjects),
                })
                .collect();

            let network_policy = NetworkPolicy {
                metadata: meta(HOKU_OBJECT),
                spec: Some(NetworkPolicySpec {
                    policy_types: Some(vec!["Ingress".to_owned()]),
                    ingress: Some(vec![NetworkPolicyIngressRule {
                        from: Some(vec![
                            NetworkPolicyPeer {
                                pod_selector: Some(LabelSelector::default()),
                                ..Default::default()
                            },
                            NetworkPolicyPeer {
                                namespace_selector: Some(LabelSelector {
                                    match_labels: Some(BTreeMap::from([(
                                        INGRESS_LABEL.to_owned(),
                                        "true".to_owned(),
                                    )])),
                                    ..Default::default()
                                }),
                                ..Default::default()
                            },
                        ]),
                        ..Default::default()
                    }]),
                    ..Default::default()
                }),
            };

            Ok(Desired {
                environment: env_name,
                namespace,
                quota,
                limits,
                bindings,
                network_policy,
            })
        })
        .collect()
}

async fn reconcile(team: Arc<Team>, ctx: Arc<Ctx>) -> Result<Action, Error> {
    let ns = team.namespace().ok_or(Error::MissingNamespace)?;
    let api = Api::<Team>::namespaced(ctx.client.clone(), &ns);
    finalizer(&api, TEAM_FINALIZER, team, |event| async move {
        match event {
            finalizer::Event::Apply(team) => apply(team, &ctx).await,
            finalizer::Event::Cleanup(team) => cleanup(team, &ctx).await,
        }
    })
    .await
    .map_err(|e| Error::Finalizer(Box::new(e)))
}

fn team_selector(org: &str, team: &str) -> String {
    format!("{LABEL_MANAGED_BY}={MANAGED_BY},{LABEL_ORGANIZATION}={org},{LABEL_TEAM}={team}")
}

fn org_name_of(team: &Team) -> Result<String, Error> {
    let ns = team.namespace().ok_or(Error::MissingNamespace)?;
    org_from_namespace(&ns)
        .map(str::to_owned)
        .ok_or(Error::NotInOrgNamespace(ns))
}

async fn apply(team: Arc<Team>, ctx: &Ctx) -> Result<Action, Error> {
    let client = &ctx.client;
    let team_name = team.name_any();
    let org_ns = team.namespace().ok_or(Error::MissingNamespace)?;
    let org_name = org_name_of(&team)?;

    let org = Api::<Organization>::all(client.clone())
        .get_opt(&org_name)
        .await?
        .ok_or_else(|| Error::OrganizationNotFound(org_name.clone()))?;
    let envs = Api::<Environment>::namespaced(client.clone(), &org_ns)
        .list(&ListParams::default())
        .await?
        .items;

    // Team members can read their org's Teams/Environments (e.g. for `hoku status`).
    // Owned by the Team (same namespace), so it is garbage-collected with it.
    let members_rb = RoleBinding {
        metadata: ObjectMeta {
            name: Some(format!("hoku-team-{team_name}")),
            namespace: Some(org_ns.clone()),
            owner_references: Some(vec![
                team.controller_owner_ref(&()).ok_or(Error::MissingName)?,
            ]),
            ..Default::default()
        },
        role_ref: RoleRef {
            api_group: Some(RBAC_GROUP.to_owned()),
            kind: "ClusterRole".to_owned(),
            name: CLUSTER_ROLE_ORG_MEMBER.to_owned(),
        },
        subjects: Some(
            team.spec
                .members
                .iter()
                .map(|m| (&m.subject).into())
                .collect(),
        ),
    };
    apply_namespaced(client, &members_rb).await?;

    let ns_api = Api::<Namespace>::all(client.clone());
    let pp = PatchParams::apply(FIELD_MANAGER).force();
    let mut statuses = Vec::new();

    for d in desired(&team, &org, &envs)? {
        let ns = d.namespace.name_any();

        // Never take over a namespace that belongs to someone else.
        if let Some(existing) = ns_api.get_opt(&ns).await? {
            let l = existing.labels();
            if l.get(LABEL_ORGANIZATION) != Some(&org_name) || l.get(LABEL_TEAM) != Some(&team_name)
            {
                return Err(Error::NamespaceConflict(ns));
            }
        }

        let applied = ns_api.patch(&ns, &pp, &Patch::Apply(&d.namespace)).await?;
        match &d.quota {
            Some(q) => drop(apply_namespaced(client, q).await?),
            None => delete_namespaced::<ResourceQuota>(client, &ns, HOKU_OBJECT).await?,
        }
        match &d.limits {
            Some(l) => drop(apply_namespaced(client, l).await?),
            None => delete_namespaced::<LimitRange>(client, &ns, HOKU_OBJECT).await?,
        }
        for rb in &d.bindings {
            apply_namespaced(client, rb).await?;
        }
        apply_namespaced(client, &d.network_policy).await?;

        let ready = applied.status.and_then(|s| s.phase).as_deref() == Some("Active");
        statuses.push(serde_json::json!({
            "environment": d.environment,
            "namespace": ns,
            "ready": ready,
        }));
    }

    // Garbage-collect namespaces of environments that no longer exist.
    let lp = ListParams::default().labels(&team_selector(&org_name, &team_name));
    for ns in ns_api.list(&lp).await? {
        let env = ns
            .labels()
            .get(LABEL_ENVIRONMENT)
            .cloned()
            .unwrap_or_default();
        let wanted = envs.iter().any(|e| e.name_any() == env);
        if !wanted && ns.metadata.deletion_timestamp.is_none() {
            info!(team = %team_name, namespace = %ns.name_any(), "deleting namespace of removed environment");
            ns_api
                .delete(&ns.name_any(), &DeleteParams::default())
                .await?;
        }
    }

    let status = serde_json::json!({ "status": { "namespaces": statuses } });
    Api::<Team>::namespaced(client.clone(), &org_ns)
        .patch_status(&team_name, &PatchParams::default(), &Patch::Merge(&status))
        .await?;

    Ok(Action::requeue(Duration::from_secs(300)))
}

/// Team is being deleted: remove all its namespaces, then let the finalizer go.
async fn cleanup(team: Arc<Team>, ctx: &Ctx) -> Result<Action, Error> {
    let org_name = org_name_of(&team)?;
    let ns_api = Api::<Namespace>::all(ctx.client.clone());
    let lp = ListParams::default().labels(&team_selector(&org_name, &team.name_any()));
    for ns in ns_api.list(&lp).await? {
        if ns.metadata.deletion_timestamp.is_none() {
            info!(team = %team.name_any(), namespace = %ns.name_any(), "deleting namespace of deleted team");
            ns_api
                .delete(&ns.name_any(), &DeleteParams::default())
                .await?;
        }
    }

    Ok(Action::await_change())
}

fn teams_in(store: &Store<Team>, org_ns: &str) -> Vec<ObjectRef<Team>> {
    store
        .state()
        .iter()
        .filter(|t| t.namespace().as_deref() == Some(org_ns))
        .map(|t| ObjectRef::from_obj(t.as_ref()))
        .collect()
}

pub async fn run(ctx: Arc<Ctx>) {
    let client = ctx.client.clone();
    let controller = Controller::new(Api::<Team>::all(client.clone()), watcher::Config::default());
    let env_store = controller.store();
    let org_store = env_store.clone();

    controller
        // Tenant namespaces are owned by the org, so map them back to their team by label.
        .watches(
            Api::<Namespace>::all(client.clone()),
            watcher::Config::default().labels(&format!("{LABEL_MANAGED_BY}={MANAGED_BY}")),
            |ns| {
                let l = ns.labels();
                let org_ns = org_namespace(l.get(LABEL_ORGANIZATION)?).ok()?;
                Some(ObjectRef::<Team>::new(l.get(LABEL_TEAM)?).within(&org_ns))
            },
        )
        .watches(
            Api::<Environment>::all(client.clone()),
            watcher::Config::default(),
            move |env| teams_in(&env_store, env.namespace().as_deref().unwrap_or_default()),
        )
        .watches(
            Api::<Organization>::all(client),
            watcher::Config::default(),
            move |org| {
                org_namespace(&org.name_any())
                    .map(|ns| teams_in(&org_store, &ns))
                    .unwrap_or_default()
            },
        )
        .shutdown_on_signal()
        .run(reconcile, error_policy, ctx)
        .for_each(|res| async move {
            match res {
                Ok((obj, _)) => info!(team = %obj.name, "reconciled"),
                Err(e) => warn!(error = %e, "team controller error"),
            }
        })
        .await;
}

#[cfg(test)]
mod tests {
    use super::*;
    use hoku_core::{
        EnvironmentSpec, OrgMember, OrgRole, OrganizationSpec, Subject as HokuSubject, SubjectKind,
        TeamMember, TeamRole, TeamSpec,
    };

    fn user(name: &str) -> HokuSubject {
        HokuSubject {
            kind: SubjectKind::User,
            name: name.into(),
        }
    }

    fn team(name: &str, members: Vec<TeamMember>) -> Team {
        let mut t = Team::new(
            name,
            TeamSpec {
                display_name: None,
                members,
            },
        );

        t.metadata.namespace = Some("hoku-org-acme".into());
        t.metadata.uid = Some("team-uid".into());

        t
    }

    fn org(members: Vec<OrgMember>) -> Organization {
        let mut o = Organization::new(
            "acme",
            OrganizationSpec {
                display_name: None,
                members,
            },
        );

        o.metadata.uid = Some("org-uid".into());

        o
    }

    fn env(name: &str, protected: bool, quota: Option<Quota>) -> Environment {
        Environment::new(
            name,
            EnvironmentSpec {
                display_name: None,
                order: 0,
                protected,
                quota,
                default_limits: None,
            },
        )
    }

    fn subjects_of(d: &Desired, role: &str) -> Vec<String> {
        d.bindings
            .iter()
            .find(|b| b.name_any() == role)
            .and_then(|b| b.subjects.clone())
            .unwrap_or_default()
            .into_iter()
            .map(|s| s.name)
            .collect()
    }

    #[test]
    fn one_namespace_per_environment() {
        let t = team("payments", vec![]);
        let d = desired(
            &t,
            &org(vec![]),
            &[env("dev", false, None), env("prod", true, None)],
        )
        .unwrap();
        let names: Vec<_> = d.iter().map(|d| d.namespace.name_any()).collect();

        assert_eq!(names, ["acme--payments--dev", "acme--payments--prod"]);
        assert_eq!(d[0].namespace.owner_references()[0].uid, "org-uid");
        assert_eq!(
            d[0].bindings.len(),
            3,
            "all three bindings are always emitted"
        );
    }

    #[test]
    fn developer_is_viewer_in_protected_env() {
        let t = team(
            "payments",
            vec![TeamMember {
                subject: user("alice"),
                role: TeamRole::Developer,
            }],
        );
        let d = desired(
            &t,
            &org(vec![]),
            &[env("dev", false, None), env("prod", true, None)],
        )
        .unwrap();

        assert_eq!(subjects_of(&d[0], CLUSTER_ROLE_DEVELOPER), ["alice"]);
        assert!(subjects_of(&d[1], CLUSTER_ROLE_DEVELOPER).is_empty());
        assert_eq!(subjects_of(&d[1], CLUSTER_ROLE_VIEWER), ["alice"]);
    }

    #[test]
    fn org_owner_is_admin_everywhere() {
        let o = org(vec![
            OrgMember {
                subject: user("boss"),
                role: OrgRole::Owner,
            },
            OrgMember {
                subject: user("bob"),
                role: OrgRole::Member,
            },
        ]);
        let d = desired(
            &team("payments", vec![]),
            &o,
            &[env("dev", false, None), env("prod", true, None)],
        )
        .unwrap();
        for d in &d {
            assert_eq!(subjects_of(d, CLUSTER_ROLE_ADMIN), ["boss"]);
        }
    }

    #[test]
    fn quota_only_when_configured() {
        let quota = Quota {
            pods: Some(10),
            ..Default::default()
        };
        let d = desired(
            &team("payments", vec![]),
            &org(vec![]),
            &[env("dev", false, None), env("prod", false, Some(quota))],
        )
        .unwrap();

        assert!(d[0].quota.is_none());

        let hard = d[1]
            .quota
            .as_ref()
            .unwrap()
            .spec
            .as_ref()
            .unwrap()
            .hard
            .clone()
            .unwrap();

        assert_eq!(hard["pods"], Quantity("10".into()));
    }

    #[test]
    fn too_long_namespace_is_an_error() {
        let t = team(&"t".repeat(40), vec![]);
        let err = desired(&t, &org(vec![]), &[env(&"e".repeat(30), false, None)]).unwrap_err();

        assert!(matches!(err, Error::Naming(_)));
    }
}
