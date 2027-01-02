pub mod application;
pub mod organization;
pub mod team;

use std::fmt::Debug;

use k8s_openapi::NamespaceResourceScope;
use kube::{
    Client, Resource, ResourceExt,
    api::{Api, DeleteParams, Patch, PatchParams, Preconditions},
};
use serde::{Serialize, de::DeserializeOwned};

use crate::{ctx::FIELD_MANAGER, error::Error};

fn is_owned_by<K: ResourceExt>(obj: &K, owner_uid: &str) -> bool {
    obj.owner_references().iter().any(|o| o.uid == owner_uid)
}

pub async fn apply_namespaced<K>(client: &Client, obj: &K) -> Result<K, Error>
where
    K: Resource<DynamicType = (), Scope = NamespaceResourceScope>
        + Clone
        + Debug
        + Serialize
        + DeserializeOwned,
{
    let ns = obj
        .meta()
        .namespace
        .as_deref()
        .ok_or(Error::MissingNamespace)?;
    let name = obj.meta().name.as_deref().ok_or(Error::MissingName)?;
    let pp = PatchParams::apply(FIELD_MANAGER).force();

    Ok(Api::<K>::namespaced(client.clone(), ns)
        .patch(name, &pp, &Patch::Apply(obj))
        .await?)
}

pub async fn delete_namespaced<K>(client: &Client, ns: &str, name: &str) -> Result<(), Error>
where
    K: Resource<DynamicType = (), Scope = NamespaceResourceScope>
        + Clone
        + Debug
        + DeserializeOwned,
{
    let api = Api::<K>::namespaced(client.clone(), ns);
    if api.get_opt(name).await?.is_some() {
        api.delete(name, &DeleteParams::default()).await?;
    }

    Ok(())
}

pub async fn delete_owned_service<K>(
    client: &Client,
    ns: &str,
    name: &str,
    owner_uid: &str,
) -> Result<(), Error>
where
    K: Resource<DynamicType = (), Scope = NamespaceResourceScope>
        + Clone
        + Debug
        + DeserializeOwned,
{
    let api = Api::<K>::namespaced(client.clone(), ns);
    let Some(obj) = api.get_opt(name).await? else {
        return Ok(());
    };
    if is_owned_by(&obj, owner_uid) {
        let dp = DeleteParams::default().preconditions(Preconditions {
            uid: obj.uid(),
            resource_version: None,
        });
        api.delete(name, &dp).await?;
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use k8s_openapi::{api::core::v1::Service, apimachinery::pkg::apis::meta::v1::OwnerReference};
    use kube::api::ObjectMeta;

    use super::*;

    fn service_owned_by(uids: &[&str]) -> Service {
        Service {
            metadata: ObjectMeta {
                owner_references: Some(
                    uids.iter()
                        .map(|uid| OwnerReference {
                            uid: (*uid).to_owned(),
                            ..Default::default()
                        })
                        .collect(),
                ),
                ..Default::default()
            },
            ..Default::default()
        }
    }

    #[test]
    fn ownership_is_checked_by_uid() {
        assert!(is_owned_by(&service_owned_by(&["app"]), "app"));
        assert!(is_owned_by(&service_owned_by(&["other", "app"]), "app"));
        assert!(!is_owned_by(&service_owned_by(&["other"]), "app"));
        assert!(!is_owned_by(&service_owned_by(&[]), "app"));
    }
}
