//! Unix-сокет: JSON по строке на сообщение.

use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::Ordering;

use anyhow::{Result, bail};
use sp_proto::{ClientMsg, Event, Request, Response, ServerMsg};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::{broadcast, mpsc};
use tracing::{debug, warn};

use crate::engine::Engine;

pub async fn bind(path: &Path) -> Result<UnixListener> {
    if path.exists() {
        if UnixStream::connect(path).await.is_ok() {
            bail!("демон уже запущен ({})", path.display());
        }
        let _ = std::fs::remove_file(path);
    }
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let listener = UnixListener::bind(path)?;
    crate::auth::restrict(path);
    Ok(listener)
}

pub async fn serve(engine: Arc<Engine>, listener: UnixListener) {
    loop {
        match listener.accept().await {
            Ok((stream, _)) => {
                let engine = engine.clone();
                tokio::spawn(async move { connection(engine, stream).await });
            }
            Err(e) => warn!("accept: {e}"),
        }
    }
}

async fn connection(engine: Arc<Engine>, stream: UnixStream) {
    let (rd, mut wr) = stream.into_split();
    let (out_tx, mut out_rx) = mpsc::unbounded_channel::<String>();

    let writer = tokio::spawn(async move {
        while let Some(line) = out_rx.recv().await {
            if wr.write_all(line.as_bytes()).await.is_err() {
                break;
            }
        }
    });

    let send = |tx: &mpsc::UnboundedSender<String>, msg: &ServerMsg| {
        if let Ok(mut s) = serde_json::to_string(msg) {
            s.push('\n');
            let _ = tx.send(s);
        }
    };

    let mut subscribed: Option<tokio::task::JoinHandle<()>> = None;
    let mut wants_spectrum = false;
    let mut wants_wave = false;
    let mut lines = BufReader::new(rd).lines();
    while let Ok(Some(line)) = lines.next_line().await {
        let msg: ClientMsg = match serde_json::from_str(&line) {
            Ok(m) => m,
            Err(e) => {
                debug!("плохое сообщение: {e}");
                continue;
            }
        };
        if let Request::Subscribe { spectrum, wave } = msg.req {
            if let Some(h) = subscribed.take() {
                h.abort();
            }
            if wants_spectrum {
                engine.spectrum_subs.fetch_sub(1, Ordering::Relaxed);
            }
            if wants_wave {
                engine.wave_subs.fetch_sub(1, Ordering::Relaxed);
            }
            wants_spectrum = spectrum;
            wants_wave = wave;
            if spectrum {
                engine.spectrum_subs.fetch_add(1, Ordering::Relaxed);
            }
            if wave {
                engine.wave_subs.fetch_add(1, Ordering::Relaxed);
            }
            let mut rx = engine.events.subscribe();
            let tx = out_tx.clone();
            // текущее состояние сразу после подписки
            send(
                &tx,
                &ServerMsg::Event {
                    ev: Event::State(Box::new(engine.state())),
                },
            );
            subscribed = Some(tokio::spawn(async move {
                loop {
                    match rx.recv().await {
                        Ok(Event::Spectrum(_)) if !spectrum => {}
                        Ok(Event::Wave(_)) if !wave => {}
                        Ok(ev) => send(&tx, &ServerMsg::Event { ev }),
                        Err(broadcast::error::RecvError::Lagged(_)) => {}
                        Err(broadcast::error::RecvError::Closed) => break,
                    }
                }
            }));
            send(
                &out_tx,
                &ServerMsg::Reply {
                    id: msg.id,
                    resp: Response::Ok,
                },
            );
            continue;
        }
        let engine = engine.clone();
        let tx = out_tx.clone();
        tokio::spawn(async move {
            let resp = engine.handle(msg.req).await;
            send(&tx, &ServerMsg::Reply { id: msg.id, resp });
        });
    }

    if let Some(h) = subscribed {
        h.abort();
    }
    if wants_spectrum {
        engine.spectrum_subs.fetch_sub(1, Ordering::Relaxed);
    }
    if wants_wave {
        engine.wave_subs.fetch_sub(1, Ordering::Relaxed);
    }
    drop(out_tx);
    let _ = writer.await;
}
