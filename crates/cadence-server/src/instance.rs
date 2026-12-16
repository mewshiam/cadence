//! One process per data directory. The running instance answers a small IPC request
//! (Unix socket, Windows named pipe) so that a second start can open its dashboard
//! instead of connecting to TeamSpeak twice.

use std::future::Future;
use std::io;

use futures::TryFutureExt;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::Duration;

use cadence_core::config::IPC_PIPE_NAME;
use cadence_core::{Error, Result};
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt};

use crate::app::App;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct IpcCommand {
    pub command: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct IpcResponse {
    pub ok: bool,
    pub pid: u32,
    pub url: String,
    pub message: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IpcAction {
    Ping,
    Open,
    Stop,
    Restart,
}

fn action(name: &str) -> Option<IpcAction> {
    match name {
        "ping" => Some(IpcAction::Ping),
        "open" => Some(IpcAction::Open),
        "stop" => Some(IpcAction::Stop),
        "restart" => Some(IpcAction::Restart),
        _ => None,
    }
}

#[cfg(unix)]
fn socket_path(data_dir: &Path) -> PathBuf {
    data_dir.join(format!("{IPC_PIPE_NAME}.sock"))
}

#[cfg(windows)]
fn pipe_name() -> String {
    format!(r"\\.\pipe\{IPC_PIPE_NAME}")
}

enum Stream {
    #[cfg(unix)]
    Unix(tokio::net::UnixStream),
    #[cfg(windows)]
    Pipe(tokio::net::windows::named_pipe::NamedPipeServer),
}

impl AsyncRead for Stream {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut std::io::ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        match self.get_mut() {
            #[cfg(unix)]
            Stream::Unix(stream) => Pin::new(stream).poll_read(cx, buf),
            #[cfg(windows)]
            Stream::Pipe(stream) => Pin::new(stream).poll_read(cx, buf),
        }
    }
}

impl AsyncWrite for Stream {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        match self.get_mut() {
            #[cfg(unix)]
            Stream::Unix(stream) => Pin::new(stream).poll_write(cx, buf),
            #[cfg(windows)]
            Stream::Pipe(stream) => Pin::new(stream).poll_write(cx, buf),
        }
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        match self.get_mut() {
            #[cfg(unix)]
            Stream::Unix(stream) => Pin::new(stream).poll_flush(cx),
            #[cfg(windows)]
            Stream::Pipe(stream) => Pin::new(stream).poll_flush(cx),
        }
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        match self.get_mut() {
            #[cfg(unix)]
            Stream::Unix(stream) => Pin::new(stream).poll_shutdown(cx),
            #[cfg(windows)]
            Stream::Pipe(stream) => Pin::new(stream).poll_shutdown(cx),
        }
    }
}

/// Fails when a live Cadence process already uses this data directory.
pub async fn claim(data_dir: &Path) -> Result<()> {
    match send(data_dir, "ping").await {
        Ok(_) => Err(Error::Conflict(
            "another Cadence process is already using this data directory".into(),
        )),
        Err(_) => Ok(()),
    }
}

/// Send one command to the running instance.
pub async fn send(data_dir: &Path, command: &str) -> Result<IpcResponse> {
    #[cfg(unix)]
    let stream = Stream::Unix(
        tokio::net::UnixStream::connect(socket_path(data_dir)).map_err(Error::Io)?,
    );
    #[cfg(windows)]
    let stream = Stream::Pipe(
        tokio::net::windows::named_pipe::ClientOptions::new()
            .open(pipe_name())
            .map_err(Error::Io)?,
    );
    exchange(stream, command).await
}

async fn exchange(stream: Stream, command: &str) -> Result<IpcResponse> {
    let (reader, mut writer) = tokio::io::split(stream);
    let mut reader = tokio::io::BufReader::new(reader);
    let mut line = String::new();
    let exchange = async {
        let text = serde_json::to_string(&IpcCommand {
            command: command.to_string(),
        })
        .map_err(|e| Error::Internal(e.to_string()))?;
        writer
            .write_all(text.as_bytes())
            .await
            .map_err(Error::Io)?;
        writer.write_all(b"\n").await.map_err(Error::Io)?;
        writer.flush().await.map_err(Error::Io)?;
        reader.read_line(&mut line).await.map_err(Error::Io)?;
        Ok(())
    };
    tokio::time::timeout(Duration::from_secs(5), exchange)
        .await
        .map_err(|_| Error::Service("the running instance did not answer".into()))??;
    serde_json::from_str(&line).map_err(|e| Error::Service(format!("invalid answer: {e}")))
}

async fn serve_connection(app: &App, stream: Stream) -> Result<()> {
    let (reader, mut writer) = tokio::io::split(stream);
    let mut reader = tokio::io::BufReader::new(reader);
    let mut line = String::new();
    let read = reader.read_line(&mut line);
    tokio::time::timeout(Duration::from_secs(5), read)
        .await
        .map_err(|_| Error::Service("no command arrived".into()))?
        .map_err(Error::Io)?;
    let command: IpcCommand =
        serde_json::from_str(&line).map_err(|e| Error::InvalidInput(format!("invalid command: {e}")))?;
    let url = app.dashboard_url();
    let mut response = IpcResponse {
        ok: true,
        pid: std::process::id(),
        url: url.clone(),
        message: None,
    };
    match action(&command.command) {
        Some(IpcAction::Ping) => {}
        Some(IpcAction::Open) => match app.open_dashboard() {
            Ok(()) => {}
            Err(error) => {
                response.ok = false;
                response.message = Some(error.to_string());
            }
        },
        Some(IpcAction::Stop) => app.service.stop().await,
        Some(IpcAction::Restart) => app.service.restart().await,
        None => {
            response.ok = false;
            response.message = Some(format!("unknown command `{}`", command.command));
        }
    }
    let text = serde_json::to_string(&response).map_err(|e| Error::Internal(e.to_string()))?;
    writer
        .write_all(text.as_bytes())
        .await
        .map_err(Error::Io)?;
    writer.write_all(b"\n").await.map_err(Error::Io)?;
    writer.flush().await.map_err(Error::Io)?;
    Ok(())
}

fn spawn(app: Arc<App>, stream: Stream) {
    tokio::spawn(async move {
        if let Err(error) = serve_connection(&app, stream).await {
            tracing::debug!(target: "cadence::app", "ipc: {error}");
        }
    });
}

/// Answer IPC requests until the task is dropped.
#[cfg(unix)]
pub async fn serve(app: Arc<App>) -> Result<()> {
    let path = socket_path(&app.paths.data_dir());
    let _ = std::fs::remove_file(&path);
    let listener = tokio::net::UnixListener::bind(&path).map_err(Error::Io)?;
    loop {
        let (stream, _) = listener.accept().await.map_err(Error::Io)?;
        spawn(app.clone(), Stream::Unix(stream));
    }
}

/// Answer IPC requests until the task is dropped.
#[cfg(windows)]
pub async fn serve(app: Arc<App>) -> Result<()> {
    use tokio::net::windows::named_pipe::ServerOptions;
    let mut first = true;
    loop {
        let mut options = ServerOptions::new();
        options.first_pipe_instance(first);
        let server = match options.create(pipe_name()) {
            Ok(server) => server,
            Err(error) if first && error.kind() == io::ErrorKind::PermissionDenied => {
                return Err(Error::Conflict(
                    "another Cadence process is already using this pipe".into(),
                ))
            }
            Err(error) => return Err(Error::Io(error)),
        };
        first = false;
        server.connect().await.map_err(Error::Io)?;
        spawn(app.clone(), Stream::Pipe(server));
    }
}

#[allow(dead_code)]
fn assert_send<F: Future + Send>(_future: F) {}
