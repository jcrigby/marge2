mod api;
mod automation;
mod hub;
mod mqtt;
mod services;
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
    let hub = Arc::new(hub::Hub::new(token));

    let automations = match std::env::var("MARGE_CONFIG_DIR") {
        Ok(dir) => automation::load(std::path::Path::new(&dir)),
        Err(_) => Vec::new(),
    };
    let mut core = vec![("automation", automation::spawn(hub.clone(), automations))];

    if let Ok(host) = std::env::var("MARGE_MQTT_HOST") {
        let mqtt_port: u16 = env("MARGE_MQTT_PORT", "1883").parse().expect("MARGE_MQTT_PORT must be a port number");
        let client_id = std::env::var("MARGE_MQTT_CLIENT_ID").ok().filter(|c| !c.is_empty());
        let (network, platform) = mqtt::spawn(hub.clone(), host, mqtt_port, client_id);
        core.push(("mqtt network", network));
        core.push(("mqtt platform", platform));
    }
    // The core tasks run for the life of the process. If one stops, by a
    // panic or otherwise, Marge stops too rather than serve calls that
    // quietly do nothing.
    for (name, task) in core {
        tokio::spawn(async move {
            match task.await {
                Err(e) if e.is_panic() => eprintln!("marge: the {name} task panicked; exiting"),
                _ => eprintln!("marge: the {name} task stopped; exiting"),
            }
            std::process::exit(1);
        });
    }

    let listener = tokio::net::TcpListener::bind(("127.0.0.1", port)).await.expect("cannot bind HTTP port");
    eprintln!("marge listening on 127.0.0.1:{port}");
    axum::serve(listener, api::router(hub))
        .with_graceful_shutdown(async {
            let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()).unwrap();
            tokio::select! { _ = term.recv() => {}, _ = tokio::signal::ctrl_c() => {} }
        })
        .await
        .unwrap();
}
