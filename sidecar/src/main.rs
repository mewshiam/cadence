//! cadence-ts3 — TeamSpeak 3 sidecar for Cadence.
//!
//! Responsibilities (docs/ARCHITECTURE.md §5):
//!  * the tsclientlib connection (handshake, identity, commands, events),
//!  * the PCM jitter buffer + Opus encoder + real-time 20 ms pacer,
//!  * the JSON/IPC protocol towards the Node core.
//!
//! This process performs NO other networking and contains no proxy code:
//! TeamSpeak traffic is always direct.

mod ipc;
mod ts3;

use std::io::Write;

fn main() {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("failed to build tokio runtime");

    // Events out: one JSON object per line on stdout, written by a
    // dedicated blocking thread (stdout must be flushed line by line).
    let (event_tx, event_rx) = std::sync::mpsc::channel::<String>();
    std::thread::spawn(move || {
        let stdout = std::io::stdout();
        let mut out = stdout.lock();
        for line in event_rx {
            let _ = writeln!(out, "{line}");
            let _ = out.flush();
        }
    });

    // Frames in: length-prefixed binary on stdin. When stdin closes, the
    // Node core is gone — the sidecar exits immediately.
    let (frame_tx, frame_rx) = tokio::sync::mpsc::unbounded_channel::<ipc::StdinFrame>();
    std::thread::spawn(move || {
        if let Err(err) = ipc::read_stdin_frames(frame_tx) {
            eprintln!("ERROR stdin reader stopped: {err}");
        }
        std::process::exit(0);
    });

    runtime.block_on(async move {
        let mut sidecar = ts3::Ts3Sidecar::new(event_tx);
        sidecar.run(frame_rx).await;
    });
}
