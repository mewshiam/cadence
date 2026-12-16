//! Minimal probe: connect the engine to a local TeamSpeak server and log every event
//! for 15 seconds. Used to isolate why the connection drops ~1.5 s after the handshake.

use std::time::{Duration, Instant};

use cadence_core::{TsConnectionState, TsSettings};
use cadence_ts3::TsEngine;

#[tokio::main(flavor = "multi_thread", worker_threads = 2)]
async fn main() {
    tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::new("trace"))
        .init();
    let settings = TsSettings {
        enabled: true,
        host: "127.0.0.1".into(),
        port: 9987,
        nickname: "Cadence Probe".into(),
        connect_timeout_seconds: 10,
        reconnect_min_seconds: 5,
        reconnect_max_seconds: 5,
        ..TsSettings::default()
    };
    let (engine, task) = TsEngine::spawn(settings, tsclientlib::Identity::create(), None);
    let mut events = engine.subscribe();
    let start = Instant::now();
    let mut state_logged = 0;
    loop {
        let waited = tokio::time::timeout(Duration::from_secs(1), events.recv()).await;
        match waited {
            Ok(Ok(event)) => println!("+{:>7.3}s  {:?}", start.elapsed().as_secs_f64(), event),
            Ok(Err(_)) => break,
            Err(_) => {}
        }
        let state = engine.status().state;
        if state as u8 != state_logged {
            println!(
                "+{:>7.3}s  state -> {:?}",
                start.elapsed().as_secs_f64(),
                state
            );
            state_logged = state as u8;
        }
        if start.elapsed() > Duration::from_secs(15) {
            break;
        }
        if state == TsConnectionState::Disconnected && start.elapsed() > Duration::from_secs(3) {
            println!(
                "+{:>7.3}s  giving up: disconnected",
                start.elapsed().as_secs_f64()
            );
            break;
        }
    }
    drop(engine);
    let _ = tokio::time::timeout(Duration::from_secs(5), task).await;
}
