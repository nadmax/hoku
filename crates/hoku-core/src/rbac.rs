use k8s_openapi::api::rbac::v1 as k8s;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

pub const CLUSTER_ROLE_ADMIN: &str = "hoku-admin";
pub const CLUSTER_ROLE_DEVELOPER: &str = "hoku-developer";
pub const CLUSTER_ROLE_VIEWER: &str = "hoku-viewer";
pub const CLUSTER_ROLE_ORG_MANAGER: &str = "hoku-org-manager";
pub const CLUSTER_ROLE_ORG_MEMBER: &str = "hoku-org-member";

pub const RBAC_GROUP: &str = "rbac.authorization.k8s.io";

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Hash, JsonSchema)]
pub enum SubjectKind {
    User,
    Group,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, Hash, JsonSchema)]
pub struct Subject {
    pub kind: SubjectKind,
    #[schemars(length(min = 1))]
    pub name: String,
}

impl From<&Subject> for k8s::Subject {
    fn from(s: &Subject) -> Self {
        k8s::Subject {
            kind: match s.kind {
                SubjectKind::User => "User",
                SubjectKind::Group => "Group",
            }
            .to_owned(),
            name: s.name.clone(),
            api_group: Some(RBAC_GROUP.to_owned()),
            namespace: None,
        }
    }
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, Default, PartialEq, Eq, Hash, JsonSchema)]
pub enum OrgRole {
    Owner,
    #[default]
    Member,
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, Default, PartialEq, Eq, Hash, JsonSchema)]
pub enum TeamRole {
    Admin,
    #[default]
    Developer,
    Viewer,
}

impl OrgRole {
    pub fn cluster_role(self) -> Option<&'static str> {
        match self {
            OrgRole::Owner => Some(CLUSTER_ROLE_ADMIN),
            OrgRole::Member => None,
        }
    }
}

impl TeamRole {
    pub fn cluster_role(self, env_protected: bool) -> &'static str {
        match (self, env_protected) {
            (TeamRole::Admin, _) => CLUSTER_ROLE_ADMIN,
            (TeamRole::Developer, false) => CLUSTER_ROLE_DEVELOPER,
            (TeamRole::Developer, true) | (TeamRole::Viewer, _) => CLUSTER_ROLE_VIEWER,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn developer_is_viewer_in_protected_env() {
        assert_eq!(
            TeamRole::Developer.cluster_role(false),
            CLUSTER_ROLE_DEVELOPER
        );
        assert_eq!(TeamRole::Developer.cluster_role(true), CLUSTER_ROLE_VIEWER);
        assert_eq!(TeamRole::Admin.cluster_role(true), CLUSTER_ROLE_ADMIN);
    }

    #[test]
    fn subject_maps_to_rbac() {
        let s: k8s::Subject = (&Subject {
            kind: SubjectKind::Group,
            name: "acme:payments".into(),
        })
            .into();

        assert_eq!(s.kind, "Group");
        assert_eq!(s.api_group.as_deref(), Some(RBAC_GROUP));
    }
}
