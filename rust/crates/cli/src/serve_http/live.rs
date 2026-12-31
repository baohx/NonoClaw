//! Session-owned delivery. Each socket has a bounded outbox, so a slow or
//! disconnected viewer cannot stall the controller or other viewers.
use super::protocol::{ServerMsg, Tx};
use axum::extract::ws::Message;
use futures::SinkExt;
use std::{
    collections::{BTreeMap, VecDeque},
    sync::Arc,
    time::Duration,
};
use tokio::sync::{mpsc, Mutex};

#[derive(Clone, Default)]
pub(super) struct RunFeed(Arc<Mutex<State>>);
#[derive(Default)]
struct State {
    peers: Vec<Peer>,
    live: Option<Replay>,
    finished_revision: u64,
}
struct Replay {
    baseline: Arc<str>,
    sid: String,
    run: String,
    prompt: String,
    events: VecDeque<Arc<str>>,
    bytes: usize,
    truncated: bool,
    pending: BTreeMap<String, Arc<str>>,
}
struct Peer {
    tx: Tx,
    out: mpsc::Sender<Arc<str>>,
    worker: tokio::task::JoinHandle<()>,
}
impl Drop for Peer {
    fn drop(&mut self) {
        self.worker.abort();
    }
}
fn wire(msg: &ServerMsg) -> Arc<str> {
    serde_json::to_string(msg)
        .expect("serializable server frame")
        .into()
}
impl Replay {
    fn attached(&self, include_prompt: bool) -> Arc<str> {
        wire(&ServerMsg::RunAttached {
            session_id: self.sid.clone(),
            run_id: self.run.clone(),
            prompt: include_prompt.then(|| self.prompt.clone()),
            truncated: self.truncated,
        })
    }
}
impl State {
    fn broadcast(&mut self, frame: Arc<str>) {
        self.peers.retain(|p| {
            if p.out.try_send(frame.clone()).is_ok() {
                return true;
            }
            let tx = p.tx.clone();
            tokio::spawn(async move {
                let _ = tokio::time::timeout(Duration::from_secs(5), async {
                    tx.lock().await.close().await
                })
                .await;
            });
            false
        });
    }
}
impl RunFeed {
    pub async fn detach(&self, tx: &Tx) {
        self.0
            .lock()
            .await
            .peers
            .retain(|p| !Arc::ptr_eq(&p.tx, tx));
    }
    pub async fn attach(
        &self,
        tx: &Tx,
        mut snapshot: ServerMsg,
        session: &nonoclaw_engine::Session,
        hub: &super::session_hub::SessionHub,
        redact: bool,
    ) -> bool {
        let mut state = self.0.lock().await;
        state.peers.retain(|p| !Arc::ptr_eq(&p.tx, tx));
        let mut initial = Vec::new();
        if let Some(live) = &state.live {
            initial.push(if live.truncated {
                wire(&snapshot)
            } else {
                live.baseline.clone()
            });
            initial.push(live.attached(!live.truncated));
            initial.extend(live.events.iter().cloned());
            initial.extend(live.pending.values().cloned());
        } else {
            // A terminal may have landed between taking the snapshot and
            // subscribing. Never leave the viewer on a pre-terminal revision.
            if matches!(&snapshot, ServerMsg::MessagesLoaded{revision,..} if *revision<state.finished_revision)
            {
                let Ok(latest) = session.snapshot().await else {
                    return false;
                };
                snapshot = super::protocol::messages_loaded(
                    session.id(),
                    latest,
                    hub.cumulative_usage_json(session.id()).await,
                    redact,
                );
            }
            initial.push(wire(&snapshot));
        }
        let (out, mut rx) = mpsc::channel::<Arc<str>>(512);
        let sink = tx.clone();
        let (ready, wait) = tokio::sync::oneshot::channel();
        let worker = tokio::spawn(async move {
            let mut initial = initial.into_iter();
            let mut ready = Some(ready);
            loop {
                let frame = if let Some(frame) = initial.next() {
                    frame
                } else {
                    if let Some(ready) = ready.take() {
                        let _ = ready.send(());
                    }
                    let Some(frame) = rx.recv().await else {
                        return;
                    };
                    frame
                };
                if !matches!(
                    tokio::time::timeout(Duration::from_secs(8), async {
                        sink.lock()
                            .await
                            .send(Message::Text(frame.to_string()))
                            .await
                    })
                    .await,
                    Ok(Ok(()))
                ) {
                    let _ = tokio::time::timeout(Duration::from_secs(2), async {
                        sink.lock().await.close().await
                    })
                    .await;
                    return;
                }
            }
        });
        state.peers.push(Peer {
            tx: tx.clone(),
            out,
            worker,
        });
        drop(state);
        wait.await.is_ok()
    }
    pub async fn start(
        &self,
        run: String,
        sid: &str,
        prompt: &str,
        baseline: &ServerMsg,
        origin: Option<Tx>,
    ) {
        let live = Replay {
            sid: sid.into(),
            run,
            prompt: nonoclaw_core::redact_text(prompt),
            baseline: wire(baseline),
            events: Default::default(),
            pending: Default::default(),
            bytes: 0,
            truncated: false,
        };
        let mut state = self.0.lock().await;
        for p in &state.peers {
            let _ = p
                .out
                .try_send(live.attached(!origin.as_ref().is_some_and(|tx| Arc::ptr_eq(tx, &p.tx))));
        }
        state.live = Some(live);
    }
    pub async fn send(&self, msg: ServerMsg) {
        let frame = wire(&msg);
        let mut state = self.0.lock().await;
        if let Some(live) = &mut state.live {
            match &msg {
                ServerMsg::PermissionRequired { request_id, .. }
                | ServerMsg::QuestionRequired { request_id, .. } => {
                    live.pending.insert(request_id.clone(), frame.clone());
                }
                ServerMsg::Event { .. } => {
                    live.bytes += frame.len();
                    live.events.push_back(frame.clone());
                    while live.bytes > 4 * 1024 * 1024 || live.events.len() > 8192 {
                        live.bytes -= live.events.pop_front().unwrap().len();
                        live.truncated = true;
                    }
                }
                ServerMsg::Done {
                    session_revision, ..
                }
                | ServerMsg::RunError {
                    session_revision, ..
                } => {
                    state.finished_revision = *session_revision;
                    state.live = None;
                }
                _ => {}
            }
        }
        state.broadcast(frame);
    }
    pub async fn resolved(&self, id: &str) {
        let mut state = self.0.lock().await;
        if let Some(live) = &mut state.live {
            live.pending.remove(id);
        }
        state.broadcast(wire(&ServerMsg::PromptResolved {
            request_id: id.into(),
        }));
    }
    pub async fn finish(&self) {
        self.0.lock().await.live = None;
    }
}
pub(super) async fn send_msg(feed: &RunFeed, msg: ServerMsg) {
    feed.send(msg).await;
}
