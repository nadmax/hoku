mod controllers;
mod ctx;
mod error;

use std::sync::Arc;

use kube::Client;
use tracing::info;

use crate::ctx::Ctx;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::from_default_env())
        .init();

    let ctx = Arc::new(Ctx {
        client: Client::try_default().await?,
    });

    info!("starting hoku-operator");
    tokio::join!(
        controllers::application::run(ctx.clone()),
        controllers::organization::run(ctx.clone()),
        controllers::team::run(ctx),
    );

    Ok(())
}
