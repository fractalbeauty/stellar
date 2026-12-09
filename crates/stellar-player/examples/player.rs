use std::{path::PathBuf, sync::Arc, time::Duration};
use stellar_player::{
    atomic_float::AtomicF64,
    backend::{Backend as _, CpalBackendTask},
};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;
use tracing_subscriber::EnvFilter;

#[tokio::main]
async fn main() {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("debug")),
        )
        .init();

    let path = PathBuf::from(std::env::args().nth(1).expect("Usage: player <path>"));

    let (event_tx, _) = mpsc::unbounded_channel();

    let backend = CpalBackendTask::spawn(
        CancellationToken::new(),
        event_tx,
        Arc::new(AtomicF64::new(0.0)),
    )
    .unwrap();

    tracing::info!("Initialized backend");

    backend.play(path).unwrap();

    tokio::time::sleep(Duration::from_secs(30)).await;
}
