pub mod application;
pub mod environment;
pub mod naming;
pub mod organization;
pub mod rbac;
pub mod team;

use k8s_openapi::apiextensions_apiserver::pkg::apis::apiextensions::v1::CustomResourceDefinition;
use kube::CustomResourceExt;

pub use application::{Application, ApplicationSpec, ApplicationStatus};
pub use environment::{DefaultLimits, Environment, EnvironmentSpec, EnvironmentStatus, Quota};
pub use naming::{NamingError, labels, namespace_for};
pub use organization::{OrgMember, Organization, OrganizationSpec, OrganizationStatus};
pub use rbac::{OrgRole, Subject, SubjectKind, TeamRole};
pub use team::{Team, TeamMember, TeamNamespace, TeamSpec, TeamStatus};

pub const GROUP: &str = "hoku.dev";
pub const VERSION: &str = "v1alpha1";
pub const MANAGED_BY: &str = "hoku";

pub fn crds() -> Vec<CustomResourceDefinition> {
    vec![
        Organization::crd(),
        Environment::crd(),
        Team::crd(),
        Application::crd(),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crd_names() {
        let names: Vec<_> = crds().into_iter().filter_map(|c| c.metadata.name).collect();

        assert_eq!(
            names,
            [
                "organizations.hoku.dev",
                "environments.hoku.dev",
                "teams.hoku.dev",
                "applications.hoku.dev",
            ]
        );
    }

    #[test]
    fn spec_required_fields() {
        let expected: &[(&str, &[&str])] = &[
            ("Organization", &[]),
            ("Environment", &[]),
            ("Team", &[]),
            ("Application", &["image"]),
        ];
        for crd in crds() {
            let kind = crd.spec.names.kind.clone();
            let schema = crd.spec.versions[0]
                .schema
                .as_ref()
                .and_then(|s| s.open_api_v3_schema.as_ref())
                .expect("CRD has a schema");
            let spec = &schema.properties.as_ref().expect("schema has properties")["spec"];
            let mut required = spec.required.clone().unwrap_or_default();
            required.sort();
            let (_, want) = expected
                .iter()
                .find(|(k, _)| *k == kind)
                .unwrap_or_else(|| panic!("add {kind} to `expected`"));

            assert_eq!(required, *want, "required spec fields of {kind}");
        }
    }

    #[test]
    fn crds_reject_unusable_input() {
        let schemas: Vec<_> = crds()
            .into_iter()
            .map(|c| {
                serde_json::to_value(&c.spec.versions[0].schema).unwrap()["openAPIV3Schema"].take()
            })
            .collect();
        let [org, env, team, app] = schemas.as_slice() else {
            panic!("expected four CRDs");
        };

        for schema in [org, env, team, app] {
            assert!(
                schema["x-kubernetes-validations"][0]["rule"]
                    .as_str()
                    .unwrap()
                    .contains("self.metadata.name")
            );
        }

        let app = &app["properties"]["spec"]["properties"];
        assert_eq!(app["image"]["minLength"], 1);
        assert_eq!(app["port"]["minimum"].as_f64(), Some(1.0));
        assert_eq!(app["port"]["maximum"].as_f64(), Some(65535.0));
        assert_eq!(app["replicas"]["minimum"].as_f64(), Some(0.0));

        let env = &env["properties"]["spec"];
        assert_eq!(env["x-kubernetes-validations"].as_array().unwrap().len(), 2);
        assert_eq!(
            env["properties"]["order"]["maximum"].as_f64(),
            Some(f64::from(u32::MAX))
        );
        for group in ["quota", "defaultLimits"] {
            for field in ["cpu", "memory"] {
                assert!(env["properties"][group]["properties"][field]["pattern"].is_string());
            }
        }
    }
}
