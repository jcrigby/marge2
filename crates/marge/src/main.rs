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
    let hub = Arc::new(hub::Hub::new(token));

    let automations = match std::env::var("MARGE_CONFIG_DIR") {
        Ok(dir) => automation::load(std::path::Path::new(&dir)),
        Err(_) => Vec::new(),
    };
    automation::spawn(hub.clone(), automations);

    if let Ok(host) = std::env::var("MARGE_MQTT_HOST") {
        let mqtt_port: u16 = env("MARGE_MQTT_PORT", "1883").parse().expect("MARGE_MQTT_PORT must be a port number");
        mqtt::spawn(hub.clone(), host, mqtt_port);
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
