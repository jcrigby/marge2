mod api;
mod automation;
mod hub;
mod mqtt;
mod services;
mod storage;
mod ws;

use std::sync::Arc;

/// A setting that cannot be used: say so and stop, with the status that
/// tells a service manager not to try again.
fn unusable(message: impl std::fmt::Display) -> ! {
    tracing::error!("{message}");
    std::process::exit(2);
}

/// Log to standard error: `MARGE_LOG` chooses what (as `RUST_LOG` would:
/// `info` by default, `debug`, `marge::mqtt=debug,info`), and
/// `MARGE_LOG_FORMAT` how: `text` by default, or `json`, one object a line.
fn start_logging() {
    use std::io::IsTerminal;
    let refuse = |message: String| -> ! {
        eprintln!("marge: {message}");
        std::process::exit(2);
    };
    let filter = match std::env::var("MARGE_LOG") {
        Ok(v) if !v.is_empty() => tracing_subscriber::EnvFilter::try_new(&v)
            .unwrap_or_else(|e| refuse(format!("MARGE_LOG must be a log filter such as info or marge::mqtt=debug, not {v:?}: {e}"))),
        _ => tracing_subscriber::EnvFilter::new("info"),
    };
    let fmt = tracing_subscriber::fmt().with_env_filter(filter).with_writer(std::io::stderr);
    match std::env::var("MARGE_LOG_FORMAT").unwrap_or_default().as_str() {
        "" | "text" => fmt.with_ansi(std::io::stderr().is_terminal()).init(),
        "json" => fmt.json().with_ansi(false).init(),
        other => refuse(format!("MARGE_LOG_FORMAT must be text or json, not {other:?}")),
    }
}

/// A setting read with `parse`, or `default` when it is unset or empty.
fn setting<T: std::str::FromStr>(name: &str, default: T, what: &str) -> T {
    match std::env::var(name) {
        Ok(v) if !v.is_empty() => v.parse().unwrap_or_else(|_| unusable(format!("{name} must be {what}, not {v:?}"))),
        _ => default,
    }
}

#[tokio::main]
async fn main() {
    start_logging();
    let port: u16 = setting("MARGE_HTTP_PORT", 8124, "a port number");
    let address: std::net::IpAddr =
        setting("MARGE_HTTP_HOST", std::net::Ipv4Addr::LOCALHOST.into(), "an IP address, such as 0.0.0.0 or ::");
    let token = std::env::var("MARGE_TOKEN").unwrap_or_default();
    if token.trim().is_empty() {
        unusable("MARGE_TOKEN is unset or empty; set it to a secret bearer token");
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
            tracing::warn!("neither MARGE_STORAGE_DIR nor MARGE_CONFIG_DIR is set; nothing is kept between runs");
            None
        }
        Some(dir) => match storage::Storage::open(dir) {
            Ok(s) => Some(Arc::new(s)),
            Err(e) => unusable(format!("storage {e}; exiting")),
        },
    };
    let mqtt_settings = mqtt::Settings::read(
        |name| std::env::var(name).ok(),
        |path| std::fs::read(path).map_err(|e| format!("{path}: {e}")),
    )
    .unwrap_or_else(|e| unusable(format!("MQTT: {e}")));
    let save_states =
        storage::SaveStates::parse(std::env::var("MARGE_SAVE_STATES").ok().as_deref()).unwrap_or_else(|e| unusable(e));
    // Both files are read before anything runs: one that is there and
    // cannot be used stops Marge, rather than be overwritten.
    let unreadable = |e: String| -> ! { unusable(format!("storage {e}; exiting rather than overwrite it")) };
    let restore = storage::Restore::new(storage.clone()).unwrap_or_else(|e| unreadable(e));
    let registry = match &storage {
        Some(s) => mqtt::load_registry(s).unwrap_or_else(|e| unreadable(e)),
        None => Default::default(),
    };
    let ids = marge_core::clock::ContextIds::new(hub::random_seed());
    let hub = Arc::new(hub::Hub::with(token, storage, restore, Arc::new(hub::SystemClock::new()), ids));

    let config_dir = std::env::var("MARGE_CONFIG_DIR").ok().filter(|d| !d.is_empty()).map(std::path::PathBuf::from);
    let automations = config_dir.as_deref().map(automation::load).unwrap_or_default();
    let mut core = vec![("automation", automation::spawn(hub.clone(), automations, config_dir))];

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
                Err(e) if e.is_panic() => tracing::error!(task = name, "a core task panicked; exiting"),
                _ => tracing::error!(task = name, "a core task stopped; exiting"),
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

    let bind = std::net::SocketAddr::new(address, port);
    // The port may still be held by a Marge that is stopping: worth a retry
    // by the service manager, so not exit status 2.
    let listener = tokio::net::TcpListener::bind(bind).await.unwrap_or_else(|e| {
        tracing::error!(address = %bind, error = %e, "cannot listen");
        std::process::exit(1);
    });
    tracing::info!(address = %bind, version = env!("CARGO_PKG_VERSION"), "listening");
    let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        .unwrap_or_else(|e| unusable(format!("cannot watch for SIGTERM: {e}")));
    let signalled = Arc::new(tokio::sync::Notify::new());
    let server = axum::serve(listener, api::router(hub.clone())).with_graceful_shutdown({
        let (hub, signalled) = (hub.clone(), signalled.clone());
        async move {
            tokio::select! { _ = term.recv() => {}, _ = tokio::signal::ctrl_c() => {} }
            signalled.notify_one();
            // Runs end first, so that calls waiting on them are answered
            // and the server can finish the requests it has.
            stop_automations(&hub).await;
        }
    });
    tokio::select! {
        served = std::future::IntoFuture::into_future(server) => {
            if let Err(e) = served {
                tracing::error!(error = %e, "the HTTP server failed");
            }
        }
        _ = async {
            signalled.notified().await;
            tokio::time::sleep(DRAIN).await;
        } => tracing::warn!(after_s = DRAIN.as_secs(), "requests still open; stopping without them"),
    }
    shutdown(&hub).await;
}

/// How long a clean stop waits for open requests, well within the
/// service unit's TimeoutStopSec, which would end Marge before it saves.
const DRAIN: std::time::Duration = std::time::Duration::from_secs(5);

/// Stop every automation run and the automation task, as the oracle stops
/// its automations when it stops.
async fn stop_automations(hub: &hub::Hub) {
    hub.stopping.store(true, std::sync::atomic::Ordering::SeqCst);
    if let Some(tx) = hub.automation.get() {
        let (done, stopped) = tokio::sync::oneshot::channel();
        if tx.send(automation::Msg::Stop(done)).await.is_ok() {
            let _ = stopped.await;
        }
    }
}

/// Stop as the oracle does: say so on the birth topic and leave the
/// broker, then save the states entities take back at the next start.
async fn shutdown(hub: &hub::Hub) {
    stop_automations(hub).await;
    if let Some(tx) = hub.mqtt.get() {
        let (reply, done) = tokio::sync::oneshot::channel();
        if tx.send(mqtt::Msg::Shutdown { reply }).await.is_ok() {
            let _ = tokio::time::timeout(std::time::Duration::from_secs(5), done).await;
        }
    }
    hub.restore.save(hub, true);
    tracing::info!("stopped");
}
