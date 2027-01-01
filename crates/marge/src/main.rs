#![forbid(unsafe_code)]

mod api;
mod automation;
mod helper;
mod hub;
mod mqtt;
mod scene;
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
    let signals = watch_signals();
    let port: u16 = setting("MARGE_HTTP_PORT", 8124, "a port number");
    let address: std::net::IpAddr =
        setting("MARGE_HTTP_HOST", std::net::Ipv4Addr::LOCALHOST.into(), "an IP address, such as 0.0.0.0 or ::");
    let token = std::env::var("MARGE_TOKEN").unwrap_or_default();
    if token.trim().is_empty() {
        unusable("MARGE_TOKEN is unset or empty; set it to a secret bearer token");
    }
    // Where automations.yaml is, if anywhere. Empty is unset.
    let config_dir = std::env::var("MARGE_CONFIG_DIR").ok().filter(|d| !d.is_empty()).map(std::path::PathBuf::from);
    // What Marge remembers between runs: MARGE_STORAGE_DIR, or `.storage`
    // in the config directory, as Home Assistant keeps it.
    let storage_dir = std::env::var("MARGE_STORAGE_DIR")
        .ok()
        .filter(|d| !d.is_empty())
        .map(std::path::PathBuf::from)
        .or_else(|| config_dir.as_ref().map(|d| d.join(".storage")));
    let storage = match storage_dir {
        None => {
            tracing::warn!("neither MARGE_STORAGE_DIR nor MARGE_CONFIG_DIR is set; nothing is kept between runs");
            None
        }
        Some(dir) => match storage::Storage::open(dir) {
            Ok(s) => Some(Arc::new(s)),
            // A Marge that is still stopping holds the lock: worth a retry
            // by the service manager, so not exit status 2.
            Err(storage::OpenError::Busy(e)) => {
                tracing::error!("storage {e}; exiting");
                std::process::exit(1);
            }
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
    let time_zone = std::env::var("MARGE_TIME_ZONE").ok().filter(|z| !z.is_empty()).map_or_else(marge_core::zone::Zone::utc, |z| {
        marge_core::zone::Zone::named(&z).unwrap_or_else(|| unusable(format!("MARGE_TIME_ZONE must be a time zone such as Europe/Berlin, not {z:?}")))
    });
    let ids = marge_core::clock::ContextIds::new(hub::random_seed());
    // The harness's test clock, which it moves forward on request. Off
    // unless asked for: nothing else should move Marge's clock.
    let clock = Arc::new(hub::SystemClock::new());
    let test_clock = match std::env::var("MARGE_TEST_CLOCK").ok().as_deref().unwrap_or("") {
        "" | "off" => None,
        "advanceable" => {
            tracing::warn!("MARGE_TEST_CLOCK is advanceable: the clock moves forward when the API is asked to");
            Some(clock.clone())
        }
        // Ahead by some seconds from the start, for the harness's restarts.
        other => match other.strip_prefix("advanceable+").and_then(|s| s.parse().ok()) {
            Some(ahead) if std::time::Duration::try_from_secs_f64(ahead).is_ok() => {
                tracing::warn!("MARGE_TEST_CLOCK is advanceable, and the clock {ahead} seconds ahead");
                clock.advance(std::time::Duration::from_secs_f64(ahead));
                Some(clock.clone())
            }
            _ => unusable(format!("MARGE_TEST_CLOCK must be off, advanceable or advanceable+SECONDS, not {other:?}")),
        },
    };
    let hub = Arc::new(hub::Hub::with(token, storage, restore, clock, ids, time_zone));

    // No scripts.yaml is none, as on a fresh install. One that is there and
    // cannot be used stops Marge, matching automations.yaml.
    let scripts = match config_dir.as_deref() {
        Some(dir) if !dir.join("scripts.yaml").exists() => {
            tracing::warn!(dir = %dir.display(), "no scripts.yaml, so no scripts");
            Vec::new()
        }
        Some(dir) => automation::read_scripts(dir).unwrap_or_else(|e| unusable(format!("{e}; exiting"))),
        None => Vec::new(),
    };
    let known_scripts: std::collections::HashSet<String> = scripts.iter().map(|s| s.object_id.clone()).collect();

    // No automations.yaml is none, as on a fresh install, where the
    // oracle writes an empty one. One that is there and cannot be used
    // stops Marge, as it puts the oracle in recovery mode, running none of
    // its integrations.
    let automations = match config_dir.as_deref() {
        Some(dir) if !dir.join("automations.yaml").exists() => {
            tracing::warn!(dir = %dir.display(), "no automations.yaml, so no automations");
            Vec::new()
        }
        Some(dir) => automation::read(dir, &known_scripts).unwrap_or_else(|e| unusable(format!("{e}; exiting"))),
        None => Vec::new(),
    };
    // No scenes.yaml is none, matching scripts.yaml and automations.yaml.
    let scenes = match config_dir.as_deref() {
        Some(dir) if !dir.join("scenes.yaml").exists() => Vec::new(),
        Some(dir) => scene::read_file(dir).unwrap_or_else(|e| unusable(format!("{e}; exiting"))),
        None => Vec::new(),
    };
    scene::init(&hub, scenes, config_dir.clone());

    // Input helpers (input_boolean, input_text, input_number, input_select, input_datetime).
    let helpers = match config_dir.as_deref() {
        Some(dir) => helper::read_all(dir).unwrap_or_else(|e| unusable(format!("{e}; exiting"))),
        None => helper::LoadedHelpers::default(),
    };
    helper::init(&hub, helpers, config_dir.clone());

    let registered = match &hub.storage {
        Some(s) => s.load(automation::REGISTRY_FILE).unwrap_or_else(|e| unreadable(e)).unwrap_or_default(),
        None => Vec::new(),
    };
    let mut core = vec![("automation", automation::spawn(hub.clone(), automations, scripts, registered, config_dir))];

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
            save_and_exit(&hub, 1).await;
        });
    }

    // The automations fell too far behind: the event that did not fit is
    // lost, so Marge saves what it can and stops, as for a dead core task.
    {
        let hub = hub.clone();
        tokio::spawn(async move {
            hub.overrun.notified().await;
            save_and_exit(&hub, 1).await;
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
    let bound = listener.local_addr().unwrap_or(bind);
    tracing::info!(address = %bound, version = env!("CARGO_PKG_VERSION"), "listening");
    let server = axum::serve(listener, api::router(hub.clone(), test_clock)).with_graceful_shutdown({
        let (hub, mut signals) = (hub.clone(), signals.clone());
        async move {
            stopped(&mut signals, 1).await;
            tracing::info!("stopping");
            let deadline = {
                let (hub, mut signals) = (hub.clone(), signals.clone());
                async move {
                    let why = tokio::select! {
                        _ = tokio::time::sleep(STOP_WITHIN) => "the stop is taking too long",
                        _ = stopped(&mut signals, 2) => "signalled again",
                    };
                    tracing::error!(within_s = STOP_WITHIN.as_secs(), "{why}; saving what can be saved and exiting");
                    save_and_exit(&hub, 1).await;
                }
            };
            tokio::spawn(deadline);
            // Runs end first, so that calls waiting on them are answered
            // and the server can finish the requests it has. The states
            // are saved then too, before the drain, which is the step that
            // can be cut short; the final save adds what the drain changed.
            stop_automations(&hub).await;
            let saver = hub.clone();
            tokio::task::spawn_blocking(move || saver.restore.save(&saver, true));
        }
    });
    tokio::select! {
        served = std::future::IntoFuture::into_future(server) => {
            if let Err(e) = served {
                tracing::error!(error = %e, "the HTTP server failed");
            }
        }
        _ = async {
            let mut signals = signals.clone();
            stopped(&mut signals, 1).await;
            tokio::time::sleep(DRAIN).await;
        } => tracing::warn!(after_s = DRAIN.as_secs(), "requests still open; stopping without them"),
    }
    if shutdown(&hub).await {
        tracing::info!("stopped");
    } else {
        tracing::error!("stopped without saving everything");
        std::process::exit(1);
    }
}

/// How long a clean stop waits for open requests.
const DRAIN: std::time::Duration = std::time::Duration::from_secs(5);

/// How long a clean stop may take in all, from the signal. Past it, or on
/// a second signal, Marge saves what it can and exits, well within the
/// service unit's TimeoutStopSec (15 s), which would end it mid-save.
const STOP_WITHIN: std::time::Duration = std::time::Duration::from_secs(10);

/// How long the save of a stop that cannot wait is given.
const LAST_SAVE: std::time::Duration = std::time::Duration::from_secs(3);

/// The signals that stop Marge, SIGTERM, SIGINT and SIGHUP, counted. They
/// are watched from the start, so that none ends Marge without a save; one
/// that comes before Marge serves stops it as soon as it does.
fn watch_signals() -> tokio::sync::watch::Receiver<u32> {
    use tokio::signal::unix::{SignalKind, signal};
    let watch = |kind| signal(kind).unwrap_or_else(|e| unusable(format!("cannot watch for signals: {e}")));
    let (mut term, mut int, mut hup) =
        (watch(SignalKind::terminate()), watch(SignalKind::interrupt()), watch(SignalKind::hangup()));
    let (count, signals) = tokio::sync::watch::channel(0);
    tokio::spawn(async move {
        loop {
            tokio::select! {
                Some(()) = term.recv() => {}
                Some(()) = int.recv() => {}
                Some(()) = hup.recv() => {}
                else => break,
            }
            count.send_modify(|n| *n += 1);
        }
        // No signal can come any more: wait for ever, not stop.
        count.closed().await;
    });
    signals
}

/// Wait for the `n`th signal.
async fn stopped(signals: &mut tokio::sync::watch::Receiver<u32>, n: u32) {
    if signals.wait_for(|&seen| seen >= n).await.is_err() {
        std::future::pending::<()>().await;
    }
}

/// Save what can be saved without the help of any task, which may be the
/// one that is stuck, and exit with `code`: the states, and the registry as
/// the MQTT task last prepared it. The disk is given [`LAST_SAVE`].
async fn save_and_exit(hub: &Arc<hub::Hub>, code: i32) -> ! {
    let saver = hub.clone();
    let saved = tokio::time::timeout(LAST_SAVE, tokio::task::spawn_blocking(move || save_all(&saver))).await;
    if !matches!(saved, Ok(Ok(true))) {
        tracing::error!("exiting without saving everything");
    }
    std::process::exit(code);
}

/// Write the states, and the registry if a change to it is waiting.
/// Whether everything was written. Blocks on the disk.
fn save_all(hub: &hub::Hub) -> bool {
    let waiting = hub.unsaved_registry.lock().unwrap_or_else(|e| e.into_inner()).take();
    let registry = match (&hub.storage, waiting) {
        (Some(storage), Some(write)) => storage.write(write).is_ok(),
        _ => true,
    };
    let states = hub.restore.save(hub, true) || hub.storage.is_none();
    registry && states
}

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
/// Whether everything was saved.
async fn shutdown(hub: &Arc<hub::Hub>) -> bool {
    stop_automations(hub).await;
    let mut registry = true;
    if let Some(tx) = hub.mqtt.get() {
        let (reply, done) = tokio::sync::oneshot::channel();
        if tx.send(mqtt::Msg::Shutdown { reply }).await.is_ok() {
            // An answer that does not come leaves the registry to save_all.
            if let Ok(Ok(saved)) = tokio::time::timeout(std::time::Duration::from_secs(5), done).await {
                registry = saved;
            }
        }
    }
    let saver = hub.clone();
    let rest = tokio::task::spawn_blocking(move || save_all(&saver)).await.unwrap_or(false);
    registry && rest
}
