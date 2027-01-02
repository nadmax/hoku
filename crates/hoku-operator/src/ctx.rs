use kube::Client;

pub const FIELD_MANAGER: &str = "hoku-operator";

pub struct Ctx {
    pub client: Client,
}
