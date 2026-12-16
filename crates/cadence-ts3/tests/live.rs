//! Integration tests against a real TeamSpeak 3 server (3.13.7).
//!
//! The server is started outside cargo and must listen on `127.0.0.1:9987`; enable the
//! tests with `CADENCE_TS3_SERVER=127.0.0.1:9987` (any other value skips them, so the
//! usual `cargo test` run does not need a server).

use std::time::Duration;

use cadence_core::TsSettings;
use cadence_ts3::engine::MessageKind;
use cadence_ts3::{BotEvent, EngineCommand, TsEngine};
use tokio::sync::broadcast::Receiver;

fn init_tracing() {
    let _ = tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .with_test_writer()
        .try_init();
}

fn server() -> Option<String> {
    let address = std::env::var("CADENCE_TS3_SERVER").ok()?;
    (!address.trim().is_empty()).then_some(address)
}

fn settings(address: &str) -> TsSettings {
    TsSettings {
        enabled: true,
        host: address.split(':').next().unwrap_or("127.0.0.1").to_string(),
        port: address
            .rsplit(':')
            .next()
            .and_then(|port| port.parse().ok())
            .unwrap_or(9987),
        nickname: "Cadence Test".to_string(),
        connect_timeout_seconds: 10,
        reconnect_min_seconds: 1,
        reconnect_max_seconds: 2,
        ..TsSettings::default()
    }
}

/// Wait for the first event of a kind; other events in between are ignored. Engine errors
/// while waiting for a connection are tolerated: the server keeps a refused clone on its
/// client list for a while, so a reconnect attempt right after a connect can fail once.
async fn expect_event(events: &mut Receiver<BotEvent>, name: &str) -> BotEvent {
    let deadline = tokio::time::sleep(Duration::from_secs(25));
    tokio::pin!(deadline);
    loop {
        let event = tokio::select! {
            event = events.recv() => event.expect("event channel open"),
            _ = &mut deadline => panic!("no {name} event within 25 seconds"),
        };
        tracing::debug!(?event, "engine event");
        if let BotEvent::Error(message) = &event {
            if name != "error" {
                if name == "connected" {
                    tracing::warn!("engine error while waiting for a connection: {message}");
                    continue;
                }
                panic!("unexpected engine error while waiting for {name}: {message}");
            }
        }
        if matches!(event, BotEvent::Connected { .. }) == (name == "connected") {
            return event;
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_bot_connects_chats_and_rejoins_after_a_kick() {
    let Some(address) = server() else { return };
    init_tracing();
    // A fresh identity per run: a crashed earlier run leaves a clone connection on the
    // server (the client is not properly disconnected), and the server refuses more
    // connections of the same identity.
    let identity = tsclientlib::Identity::create();
    let (engine, task) = TsEngine::spawn(settings(&address), identity, None);
    let mut events = engine.subscribe();

    // Connect, join the default channel and see ourselves in the client list. The channel
    // list arrives right after the handshake, so the status watch is polled for it.
    let connected = expect_event(&mut events, "connected").await;
    assert!(
        matches!(connected, BotEvent::Connected { .. }),
        "expected Connected, got {connected:?}"
    );
    let status = engine.watch();
    let mut status = status;
    let deadline = tokio::time::sleep(Duration::from_secs(20));
    tokio::pin!(deadline);
    loop {
        if !status.borrow().server_name.is_empty() && !status.borrow().channel_path.is_empty() {
            break;
        }
        tokio::select! {
            changed = status.changed() => changed.expect("the status channel stays open"),
            _ = &mut deadline => panic!("the server and channel names never arrived"),
        }
    }
    // The status lists the clients of the whole server, including the ServerQuery
    // connection this test suite itself uses; the bot itself must be among them.
    let clients = engine.status().clients.clone();
    assert!(
        clients.iter().any(|client| client.name == "Cadence Test"),
        "the bot is in the client list: {clients:?}"
    );

    // Chat goes to the channel and the engine stays connected.
    engine.say("hello from cadence").await;
    engine
        .send(EngineCommand::SendMessage {
            target: MessageKind::Server,
            text: "server hello".to_string(),
        })
        .await
        .expect("the server message is accepted");
    engine
        .send(EngineCommand::SetDescription {
            description: "playing nothing".to_string(),
        })
        .await
        .expect("the description is accepted");
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(
        engine.status().can_send_audio,
        "the server lets the bot talk"
    );

    // Voice: one second of Opus frames from the built-in sender.
    for _ in 0..50 {
        engine
            .send(EngineCommand::SendVoice(vec![0x11, 0x22, 0x33, 0x44]))
            .await
            .expect("the voice packet is accepted");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    engine
        .send(EngineCommand::EndVoice)
        .await
        .expect("the end of the transmission is accepted");

    // Reconfigure (same settings) disconnects and connects again.
    engine
        .send(EngineCommand::Reconfigure(Box::new(settings(&address))))
        .await
        .expect("reconfigure is accepted");
    let second = expect_event(&mut events, "connected").await;
    assert!(
        matches!(second, BotEvent::Connected { .. }),
        "the engine connects again: {second:?}"
    );

    engine
        .send(EngineCommand::Disconnect)
        .await
        .expect("disconnect is accepted");
    tokio::time::sleep(Duration::from_millis(500)).await;
    drop(engine);
    let _ = tokio::time::timeout(Duration::from_secs(10), task).await;
}
