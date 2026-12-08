//! Асинхронный клиент демона.

use std::collections::HashMap;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use anyhow::{Context, Result, anyhow};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;
use tokio::sync::{mpsc, oneshot};

use crate::{ClientMsg, Event, Request, Response, ServerMsg};

type Pending = Arc<Mutex<HashMap<u64, oneshot::Sender<Response>>>>;

#[derive(Clone)]
pub struct Client {
    inner: Arc<Inner>,
}

struct Inner {
    tx: mpsc::UnboundedSender<String>,
    pending: Pending,
    next_id: AtomicU64,
}

impl Client {
    /// Подключается к демону. Возвращает клиента и поток событий.
    pub async fn connect(path: &Path) -> Result<(Client, mpsc::UnboundedReceiver<Event>)> {
        let stream = UnixStream::connect(path)
            .await
            .with_context(|| format!("не удалось подключиться к {}", path.display()))?;
        Ok(Self::from_stream(stream))
    }

    /// Клиент поверх готового соединения (удобно для тестов).
    pub fn from_stream(stream: UnixStream) -> (Client, mpsc::UnboundedReceiver<Event>) {
        let (rd, mut wr) = stream.into_split();
        let (tx, mut rx) = mpsc::unbounded_channel::<String>();
        let (ev_tx, ev_rx) = mpsc::unbounded_channel();
        let pending: Pending = Arc::default();

        tokio::spawn(async move {
            while let Some(line) = rx.recv().await {
                if wr.write_all(line.as_bytes()).await.is_err() {
                    break;
                }
            }
        });

        let pend = pending.clone();
        tokio::spawn(async move {
            let mut lines = BufReader::new(rd).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                match serde_json::from_str::<ServerMsg>(&line) {
                    Ok(ServerMsg::Reply { id, resp }) => {
                        if let Some(tx) = pend.lock().unwrap().remove(&id) {
                            let _ = tx.send(resp);
                        }
                    }
                    Ok(ServerMsg::Event { ev }) => {
                        if ev_tx.send(ev).is_err() {
                            // клиент не слушает события — это нормально
                        }
                    }
                    Err(_) => {}
                }
            }
            // соединение закрыто: все ожидающие запросы получат ошибку
            pend.lock().unwrap().clear();
        });

        (
            Client {
                inner: Arc::new(Inner {
                    tx,
                    pending,
                    next_id: AtomicU64::new(1),
                }),
            },
            ev_rx,
        )
    }

    /// Отправляет запрос и ждёт ответа.
    pub async fn request(&self, req: Request) -> Result<Response> {
        let id = self.inner.next_id.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = oneshot::channel();
        self.inner.pending.lock().unwrap().insert(id, tx);
        let mut line = serde_json::to_string(&ClientMsg { id, req })?;
        line.push('\n');
        self.inner
            .tx
            .send(line)
            .map_err(|_| anyhow!("демон отключился"))?;
        // старый демон молча игнорирует незнакомые команды — не ждём вечно
        let resp = match tokio::time::timeout(std::time::Duration::from_secs(30), rx).await {
            Ok(r) => r.map_err(|_| anyhow!("демон отключился"))?,
            Err(_) => {
                self.inner.pending.lock().unwrap().remove(&id);
                return Err(anyhow!(
                    "демон не ответил — возможно, он старой версии: sp stop, затем sp"
                ));
            }
        };
        match resp {
            Response::Error(e) => Err(anyhow!(e)),
            other => Ok(other),
        }
    }

    /// Отправляет запрос, не дожидаясь ответа.
    pub fn send(&self, req: Request) {
        let c = self.clone();
        tokio::spawn(async move {
            let _ = c.request(req).await;
        });
    }

    pub fn is_closed(&self) -> bool {
        self.inner.tx.is_closed()
    }
}
