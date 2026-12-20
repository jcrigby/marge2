mod api;
mod automation;
mod hub;
mod mqtt;
mod services;
mod storage;
mod ws;

use std::sync::Arc;

fn env(name: &str, default: &str) -> String {
    std::env::var(name).unwrap_or_else(|_| default.to_string())
}

#[tokio::main]
async fn main() {
    let port: u16 = env("MARGE_HTTP_PORT", "8124").parse().expect("MARGE_HTTP_PORT must be a port number");
    let token = std::env::var("MARGE_TOKEN").expect("MARGE_TOKEN must be set (bearer token for the API)");
    if token.trim().is_empty() {
        eprintln!("marge: MARGE_TOKEN is empty; set it to a secret bearer token");
        std::process::exit(2);
    }
    // What Marge remembers between runs: MARGE_STORAGE_DIR, or `.storage`
    // in the config directory, as Home Assistant keeps it.
    let storage_dir = std::env::var("MARGE_STORAGE_DIR")
        .ok()
        .filter(|d| !d.is_empty())
        .map(std::path::PathBuf::from)
        .or_else(|| std::env::var("MARGE_CONFIG_DIR").ok().map(|d| std::path::Path::new(&d).join(".storage")));
    let storage = match storage_dir {
        None => {
            eprintln!("marge: neither MARGE_STORAGE_DIR nor MARGE_CONFIG_DIR is set; nothing is kept between runs");
            None
        }
        Some(dir) => match storage::Storage::open(dir) {
            Ok(s) => Some(Arc::new(s)),
            Err(e) => {
                eprintln!("marge: storage {e}; exiting");
                std::process::exit(2);
            }
        },
    };
    let mqtt_settings = mqtt::Settings::read(
        |name| std::env::var(name).ok(),
        |path| std::fs::read(path).map_err(|e| format!("{path}: {e}")),
    )
    .unwrap_or_else(|e| {
        eprintln!("marge: MQTT: {e}");
        std::process::exit(2);
    });
    let save_states = match storage::SaveStates::parse(std::env::var("MARGE_SAVE_STATES").ok().as_deref()) {
        Ok(mode) => mode,
        Err(e) => {
            eprintln!("marge: {e}");
            std::process::exit(2);
        }
    };
    // Both files are read before anything runs: one that is there and
    // cannot be used stops Marge, rather than be overwritten.
    let unusable = |e: String| -> ! {
        eprintln!("marge: storage {e}; exiting rather than overwrite it");
        std::process::exit(2);
    };
    let restore = storage::Restore::new(storage.clone()).unwrap_or_else(|e| unusable(e));
    let registry = match &storage {
        Some(s) => mqtt::load_registry(s).unwrap_or_else(|e| unusable(e)),
        None => Default::default(),
    };
    let ids = marge_core::clock::ContextIds::new(hub::random_seed());
    let hub = Arc::new(hub::Hub::with(token, storage, restore, Arc::new(hub::SystemClock::new()), ids));

    let automations = match std::env::var("MARGE_CONFIG_DIR") {
        Ok(dir) => automation::load(std::path::Path::new(&dir)),
        Err(_) => Vec::new(),
    };
    let mut core = vec![("automation", automation::spawn(hub.clone(), automations))];

    if let Some(settings) = mqtt_settings {
        let (network, platform) = mqtt::spawn(hub.clone(), settings, registry, save_states);
        core.push(("mqtt network", network));
        core.push(("mqtt platform", platform));
    }
    // The core tasks run for the life of the process. If one stops, by a
    // panic or otherwise, Marge saves what it can and stops too, rather
    // than serve calls that quietly do nothing. During a clean stop they
    // end on purpose.
    for (name, task) in core {
        let hub = hub.clone();
        tokio::spawn(async move {
            let result = task.await;
            if hub.stopping.load(std::sync::atomic::Ordering::SeqCst) {
                return;
            }
            match result {
                Err(e) if e.is_panic() => eprintln!("marge: the {name} task panicked; exiting"),
                _ => eprintln!("marge: the {name} task stopped; exiting"),
            }
            let saver = hub.clone();
            let _ = tokio::task::spawn_blocking(move || saver.restore.save(&saver, true)).await;
            std::process::exit(1);
        });
    }

    // Saved states reach their file soon after they change, unless
    // MARGE_SAVE_STATES=ha, and replace those entities take back every
    // quarter hour, as on the oracle.
    {
        let hub = hub.clone();
        tokio::spawn(async move {
            let mut flush = tokio::time::interval(storage::FLUSH_EVERY);
            let mut snapshot = tokio::time::interval(storage::SNAPSHOT_EVERY);
            snapshot.tick().await;
            // Writing blocks on the disk, so it is done off the runtime's threads.
            loop {
                let snapshot_due = tokio::select! {
                    _ = flush.tick(), if save_states == storage::SaveStates::OnChange => false,
                    _ = snapshot.tick() => true,
                };
                let hub = hub.clone();
                let _ = tokio::task::spawn_blocking(move || {
                    if snapshot_due { hub.restore.save(&hub, true) } else { hub.restore.flush(&hub) }
                })
                .await;
            }
        });
    }

    let listener = tokio::net::TcpListener::bind(("127.0.0.1", port)).await.expect("cannot bind HTTP port");
    eprintln!("marge listening on 127.0.0.1:{port}");
    axum::serve(listener, api::router(hub.clone()))
        .with_graceful_shutdown(async {
            let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()).unwrap();
            tokio::select! { _ = term.recv() => {}, _ = tokio::signal::ctrl_c() => {} }
        })
        .await
        .unwrap();
    shutdown(&hub).await;
}

/// Stop as the oracle does: say so on the birth topic and leave the
/// broker, then save the states entities take back at the next start.
async fn shutdown(hub: &hub::Hub) {
    hub.stopping.store(true, std::sync::atomic::Ordering::SeqCst);
    if let Some(tx) = hub.mqtt.get() {
        let (reply, done) = tokio::sync::oneshot::channel();
        if tx.send(mqtt::Msg::Shutdown { reply }).await.is_ok() {
            let _ = tokio::time::timeout(std::time::Duration::from_secs(5), done).await;
        }
    }
    hub.restore.save(hub, true);
    eprintln!("marge: stopped");
}
