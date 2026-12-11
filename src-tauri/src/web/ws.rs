use std::collections::HashMap;
use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use axum::extract::ws::{Message, WebSocket};
use axum::{
    extract::{Extension, WebSocketUpgrade},
    response::IntoResponse,
};
use futures_util::{Sink, SinkExt, Stream, StreamExt};
use tokio::sync::{broadcast, mpsc};
use tokio::task::JoinHandle;
use tokio::time::{sleep_until, Instant};

use super::event_bridge::WebEvent;
use super::shutdown::ShutdownSignal;
use super::ws_attach::{self, ClientMsg, DetachReason, ServerMsg, OUTBOUND_CAPACITY};
use crate::acp::EventBusMetrics;
use crate::app_state::AppState;
use crate::logging::throttle::{LagLogThrottle, LAG_LOG_WINDOW};

/// One entry per live attach subscription. The `epoch` is the per-WS-session
/// monotonic counter assigned at spawn time; it threads through the cleanup
/// channel so a stale exit signal from a now-replaced handle cannot
/// accidentally remove the fresh handle. See the `cleanup_tx` comment in
/// `drive_connection` for full rationale.
struct ActiveSubscription {
    handle: JoinHandle<()>,
    epoch: u64,
}

impl Drop for ActiveSubscription {
    fn drop(&mut self) {
        self.handle.abort();
    }
}

async fn stop_subscription(subs: &mut HashMap<String, ActiveSubscription>, id: &str) {
    if let Some(mut old) = subs.remove(id) {
        old.handle.abort();
        let _ = (&mut old.handle).await;
    }
}

/// Apply a forwarder self-cleanup signal: remove the handle for `sub_id`
/// only if the stored epoch matches `signal_epoch`. Extracted from the
/// select! branch so the epoch-matching invariant has a unit test.
fn apply_cleanup_signal(
    subscriptions: &mut HashMap<String, ActiveSubscription>,
    sub_id: &str,
    signal_epoch: u64,
) {
    if let Some(sub) = subscriptions.get(sub_id) {
        if sub.epoch == signal_epoch {
            subscriptions.remove(sub_id);
        }
    }
}

// MUST match `WS_READY_CHANNEL` in `src/lib/transport/constants.ts`.
// Drift between the two values silently breaks the handshake (the client
// keeps waiting and falls back to the timeout warning path after 5 s).
//
// Phase 1: kept active in parallel with the new attach protocol so existing
// clients (web / remote desktop) continue to work while transports migrate.
// Phase 4 will retire this channel.
const WS_READY_CHANNEL: &str = "__ready__";
const SHUTDOWN_GRACE_BUDGET: Duration = Duration::from_millis(300);

type AttachResult = Result<(ws_attach::AttachOutcome, Arc<EventBusMetrics>), DetachReason>;
type Outbound = (mpsc::Sender<ServerMsg>, mpsc::Receiver<ServerMsg>);

fn detached(subscription_id: String, reason: DetachReason) -> ServerMsg {
    ServerMsg::Detached {
        subscription_id,
        reason,
    }
}

pub async fn ws_handler(
    ws: WebSocketUpgrade,
    Extension(state): Extension<Arc<AppState>>,
    Extension(shutdown_signal): Extension<Arc<ShutdownSignal>>,
) -> impl IntoResponse {
    ws.protocols([super::auth::WS_EVENT_PROTOCOL])
        .on_upgrade(|socket| handle_ws_connection(socket, state, shutdown_signal))
}

async fn handle_ws_connection(
    mut socket: WebSocket,
    state: Arc<AppState>,
    shutdown_signal: Arc<ShutdownSignal>,
) {
    // Late handshake guard: if shutdown already fired before this task
    // even started, exit before subscribing to anything else.
    if shutdown_signal.is_triggered() {
        let deadline = Instant::now() + SHUTDOWN_GRACE_BUDGET;
        let _ = before_deadline(deadline, socket.send(Message::Close(None))).await;
        return;
    }

    // Legacy global firehose subscriber. Removed in Phase 4 once all
    // transports use the attach protocol.
    let global_rx = state.event_broadcaster.subscribe();
    let (sink, stream) = socket.split();
    let manager = &state.connection_manager;
    let metrics = state.acp_event_bus.metrics();
    let app = &state;
    drive_connection(
        sink,
        stream,
        global_rx,
        Some(app),
        &shutdown_signal,
        mpsc::channel(OUTBOUND_CAPACITY),
        |id, connection, seq| async move {
            crate::group_chat::timeline::authorize_web_connection(app, &connection)
                .await.map_err(|_| DetachReason::ConnectionGone)?;
            let outcome = ws_attach::handle_attach(manager, metrics, id, connection, seq).await?;
            Ok((outcome, metrics.clone()))
        },
    )
    .await;
}

async fn drive_connection<W, R, F>(
    mut sink: W,
    mut stream: R,
    global_rx: broadcast::Receiver<WebEvent>,
    app: Option<&AppState>,
    shutdown_signal: &ShutdownSignal,
    (outbound_tx, outbound_rx): Outbound,
    attach: impl Fn(String, String, Option<u64>) -> F,
) where
    W: Sink<Message, Error = axum::Error> + Unpin,
    R: Stream<Item = Result<Message, axum::Error>> + Unpin,
    F: Future<Output = AttachResult>,
{
    // Cleanup channel: forwarders signal `(subscription_id, epoch)` here
    // when they self-exit (lagged / channel closed) so the main loop drops
    // the now-completed `JoinHandle` from `subscriptions`. Without this,
    // dead handles would sit in the map until socket close. Sized at
    // OUTBOUND_CAPACITY which comfortably covers a burst of simultaneous
    // forwarder exits; on overflow the forwarder's `try_send` no-ops and
    // the socket-close drain still reaps everything.
    //
    // The epoch is what makes the cleanup race-free. `JoinHandle::is_finished()`
    // looked tempting but is racy on multi-threaded Tokio — the cleanup
    // signal can land before the runtime has marked the JoinHandle's slot
    // finished. Instead, each Attach allocates a fresh u64 epoch (monotonic
    // per WS session) and stores it alongside the handle. The cleanup
    // branch only removes when the stored epoch matches the signal's
    // epoch — re-attaching with the same subscription_id stamps a new
    // epoch so any stale signal from the previous handle becomes a no-op.
    let (cleanup_tx, cleanup_rx) = mpsc::channel::<(String, u64)>(OUTBOUND_CAPACITY);

    // Track active attach subscriptions on this socket so a `detach`
    // message can abort the matching forwarder task and so we can clean
    // them all up on socket close. Each entry stores the forwarder's
    // epoch (see cleanup channel above) alongside the JoinHandle.
    let mut subscriptions: HashMap<String, ActiveSubscription> = HashMap::new();
    let mut next_epoch: u64 = 0;

    // Server→client ready handshake (legacy `__ready__` frame). Phase 1
    // keeps this so unmigrated transports still gate `acp_connect` on the
    // server-side receiver being subscribed. New attach-protocol clients
    // ignore this frame (channel name doesn't match any attach payload).
    let ready_payload = serde_json::json!({
        "channel": WS_READY_CHANNEL,
        "payload": null,
    });
    let shutting_down = {
        tokio::select! {
            biased;
            _ = shutdown_signal.wait() => true,
            _ = async {
                if let Err(e) = sink.send(Message::Text(ready_payload.to_string().into())).await {
                    tracing::warn!("[WS][WARN] failed to send __ready__ frame: {e}");
                    return;
                }
                tokio::select! {
                    _ = read_commands(
                        &mut stream, cleanup_rx, &outbound_tx, &cleanup_tx,
                        &mut subscriptions, &mut next_epoch, &attach,
                    ) => {}
                    _ = write_frames(&mut sink, outbound_rx, global_rx, app) => {}
                }
            } => false,
        }
    };

    // Draining drops the active entries and aborts their forwarders.
    let deadline = shutting_down.then(|| Instant::now() + SHUTDOWN_GRACE_BUDGET);
    let sub_ids: Vec<_> = subscriptions
        .drain()
        .filter_map(|(id, _)| shutting_down.then_some(id))
        .collect();
    let Some(deadline) = deadline else { return };
    // A cancelled send can leave an accepted frame on the original sink.
    if !before_deadline(deadline, sink.flush()).await {
        return;
    }
    for subscription_id in sub_ids {
        let frame = detached(subscription_id, DetachReason::ServerShutdown);
        if let Ok(text) = serde_json::to_string(&frame) {
            if !before_deadline(deadline, sink.send(Message::Text(text.into()))).await {
                return;
            }
        }
        tokio::task::yield_now().await;
    }
    let _ = before_deadline(deadline, sink.send(Message::Close(None))).await;
}

async fn before_deadline(
    deadline: Instant,
    write: impl Future<Output = Result<(), axum::Error>>,
) -> bool {
    if Instant::now() >= deadline {
        return false;
    }
    tokio::select! {
        biased;
        _ = sleep_until(deadline) => false,
        result = write => result.is_ok(),
    }
}

async fn write_frames(
    sink: &mut (impl Sink<Message, Error = axum::Error> + Unpin),
    mut outbound_rx: mpsc::Receiver<ServerMsg>,
    mut global_rx: broadcast::Receiver<WebEvent>,
    app: Option<&AppState>,
) {
    // Throttles the per-connection global-firehose lag WARN so a slow client
    // reading behind a steady side-channel stream can't trickle near-duplicate
    // lines. Task-local: one instance per WS connection.
    let mut lag_throttle = LagLogThrottle::new(LAG_LOG_WINDOW);

    loop {
        tokio::select! {
            // Outbound queue (per-attach forwarders + main-loop direct sends).
            outgoing = outbound_rx.recv() => {
                match outgoing {
                    Some(msg) => {
                        match serde_json::to_string(&msg) {
                            Ok(text) => {
                                if sink.send(Message::Text(text.into())).await.is_err() {
                                    break;
                                }
                            }
                            Err(e) => {
                                tracing::warn!("[WS][WARN] failed to serialize ServerMsg: {e}");
                            }
                        }
                    }
                    // Channel closed only when all senders dropped — i.e. this
                    // task itself dropped `outbound_tx` AND every spawned
                    // forwarder exited. Won't happen while the loop runs.
                    None => break,
                }
            }

            // Legacy global firehose. Forwarded as-is (uses the old
            // `WebEvent { channel, payload }` shape, not the attach
            // protocol's `ServerMsg`).
            result = global_rx.recv() => {
                match result {
                    Ok(event) => {
                        if !can_forward_event(app, &event).await {
                            continue;
                        }
                        if let Ok(msg) = serde_json::to_string(&event) {
                            if sink.send(Message::Text(msg.into())).await.is_err() {
                                break;
                            }
                        }
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(n)) => {
                        if let Some(s) = lag_throttle.record(n) {
                            tracing::warn!(
                                "[WS][WARN] global receiver lagged: skipped {} events across \
                                 {} occurrence(s) in the last {}s",
                                s.dropped,
                                s.occurrences,
                                LAG_LOG_WINDOW.as_secs()
                            );
                        }
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => {
                        break;
                    }
                }
            }
        }
        tokio::task::yield_now().await;
    }
}

async fn can_forward_event(app: Option<&AppState>, event: &WebEvent) -> bool {
    use crate::db::service::todo_service::audit::REVIEW_UPDATED_REASON;
    use crate::db::service::todo_service::suggestion::CHANGED_EVENT;
    use crate::group_chat::{room_run::GroupChatRuntime, timeline};

    if !matches!(event.channel.as_str(), CHANGED_EVENT | "todo://conversation-sync") {
        return true;
    }
    let Some(app) = app else { return false };
    let Some(cid) = event.payload.get("conversationId")
        .and_then(serde_json::Value::as_i64)
        .and_then(|id| i32::try_from(id).ok()) else { return false };
    if cid == 0 {
        return event.channel == "todo://conversation-sync"
            && event.payload.get("reason").and_then(serde_json::Value::as_str) == Some(REVIEW_UPDATED_REASON)
            && ["activeGoalId", "eventId"].iter().all(|key| event.payload.get(*key).is_none_or(serde_json::Value::is_null));
    }
    if event.channel == CHANGED_EVENT {
        let Some(room) = event.payload.get("roomId").and_then(serde_json::Value::as_str) else {
            return false;
        };
        if timeline::authorized_room(&GroupChatRuntime::for_web(app), room).await.is_err() {
            return false;
        }
    }
    timeline::authorize_web_conversation(app, cid).await.is_ok()
}

async fn read_commands<F: Future<Output = AttachResult>>(
    stream: &mut (impl Stream<Item = Result<Message, axum::Error>> + Unpin),
    mut cleanup_rx: mpsc::Receiver<(String, u64)>,
    outbound_tx: &mpsc::Sender<ServerMsg>,
    cleanup_tx: &mpsc::Sender<(String, u64)>,
    subscriptions: &mut HashMap<String, ActiveSubscription>,
    next_epoch: &mut u64,
    attach: &impl Fn(String, String, Option<u64>) -> F,
) {
    loop {
        tokio::select! {
            cleanup = cleanup_rx.recv() => {
                if let Some((sub_id, signal_epoch)) = cleanup {
                    apply_cleanup_signal(subscriptions, &sub_id, signal_epoch);
                }
            }
            msg = stream.next() => {
                match msg {
                    Some(Ok(Message::Text(text))) => {
                        match serde_json::from_str::<ClientMsg>(&text) {
                            Ok(cmsg) => {
                                handle_client_msg(
                                    cmsg,
                                    attach,
                                    outbound_tx,
                                    cleanup_tx,
                                    subscriptions,
                                    next_epoch,
                                ).await;
                            }
                            Err(e) => {
                                tracing::warn!("[WS][WARN] malformed client message: {e}");
                            }
                        }
                    }
                    Some(Ok(Message::Binary(_) | Message::Ping(_) | Message::Pong(_))) => {}
                    Some(Ok(Message::Close(_))) | Some(Err(_)) | None => return,
                }
            }
        }
        tokio::task::yield_now().await;
    }
}

async fn handle_client_msg<F: Future<Output = AttachResult>>(
    msg: ClientMsg,
    attach: &impl Fn(String, String, Option<u64>) -> F,
    outbound_tx: &mpsc::Sender<ServerMsg>,
    cleanup_tx: &mpsc::Sender<(String, u64)>,
    subscriptions: &mut HashMap<String, ActiveSubscription>,
    next_epoch: &mut u64,
) {
    match msg {
        ClientMsg::Attach {
            subscription_id,
            connection_id,
            since_seq,
        } => {
            stop_subscription(subscriptions, &subscription_id).await;

            match attach(subscription_id.clone(), connection_id, since_seq).await {
                Ok((outcome, metrics)) => {
                    // Send the initial frame (snapshot or replay) BEFORE
                    // spawning the forwarder so the client sees state
                    // before the first live event.
                    if outbound_tx.send(outcome.initial_msg).await.is_err() {
                        return;
                    }
                    // Allocate a fresh epoch for this spawn. wrapping_add is
                    // defensive — u64 overflow per WS session is impossible
                    // in practice (would require ~10^19 attaches on one
                    // socket) but the wrap behavior is well-defined and
                    // matches our epoch-equality semantics.
                    *next_epoch = next_epoch.wrapping_add(1);
                    let epoch = *next_epoch;
                    let handle = ws_attach::spawn_forwarder(
                        subscription_id.clone(),
                        epoch,
                        metrics,
                        outcome.receiver,
                        outbound_tx.clone(),
                        cleanup_tx.clone(),
                    );
                    subscriptions.insert(subscription_id, ActiveSubscription { handle, epoch });
                }
                Err(reason) => {
                    let _ = outbound_tx.send(detached(subscription_id, reason)).await;
                }
            }
        }
        ClientMsg::Detach { subscription_id } => {
            stop_subscription(subscriptions, &subscription_id).await;
        }
        ClientMsg::Ping => {
            let _ = outbound_tx.send(ServerMsg::Pong).await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::event_bridge::WebEventBroadcaster;
    use super::*;
    use crate::acp::types::{AcpEvent, EventEnvelope};
    use futures_util::{poll, stream};
    use serde_json::{json, Value};
    use std::cell::{Cell, RefCell};
    use std::future::{ready, Ready};
    use std::pin::Pin;
    use std::task::{Context, Poll};
    use tokio::time::advance;

    #[tokio::test]
    async fn web_forwards_only_identifier_free_global_todo_review_updates() {
        let db = crate::db::test_helpers::fresh_in_memory_db().await;
        let dir = tempfile::tempdir().unwrap();
        let app = AppState::new_for_test(db, dir.path().to_owned());
        let mut payload = json!({
            "conversationId": 0, "reason": "review_updated", "eventId": null, "activeGoalId": null,
        });
        let event = |payload| WebEvent {
            channel: "todo://conversation-sync".into(), payload: Arc::new(payload),
        };
        assert!(can_forward_event(Some(&app), &event(payload.clone())).await);
        payload["eventId"] = json!("event-id");
        assert!(!can_forward_event(Some(&app), &event(payload.clone())).await);
        payload["eventId"] = Value::Null;
        payload["reason"] = json!("goal_deleted");
        assert!(!can_forward_event(Some(&app), &event(payload)).await);
    }

    type Incoming = Option<Result<Message, axum::Error>>;
    type Events = broadcast::Sender<Arc<EventEnvelope>>;
    type Connection<'a> = (
        Pin<Box<dyn Future<Output = ()> + 'a>>,
        mpsc::Sender<ServerMsg>,
    );

    #[derive(Default)]
    struct Fixture {
        input: Cell<Option<(Incoming, bool)>>,
        frames: RefCell<Vec<Message>>,
        sink_calls: RefCell<Vec<&'static str>>,
        flush_gate: Cell<Option<Result<usize, ()>>>,
        global: WebEventBroadcaster,
        shutdown: ShutdownSignal,
    }

    impl Fixture {
        async fn open<'a>(&'a self, events: &'a Events, stall: bool) -> Connection<'a> {
            let (tx, rx) = mpsc::channel(1);
            let enqueue = tx.clone();
            let stream = stream::poll_fn(move |_| {
                // Fill during the input poll so the old select cannot drain first.
                self.input.take().map_or(Poll::Pending, |(next, fill)| {
                    if fill {
                        let old = detached("queued".into(), DetachReason::Lagged);
                        enqueue.try_send(old).unwrap();
                    }
                    Poll::Ready(next)
                })
            });
            let mut io = Box::pin(drive_connection(
                self,
                stream,
                self.global.subscribe(),
                None,
                &self.shutdown,
                (tx.clone(), rx),
                source(events),
            ));
            if stall {
                // Let ready and a's initial flush, then hold b's accepted initial.
                self.flush_gate.set(Some(Ok(2)));
                for id in ["a", "b"] {
                    self.send(command("attach", id), false);
                    pump(&mut io, 3).await;
                }
                assert_eq!(events.receiver_count(), 2);
                assert_eq!(self.frames.borrow().len(), 3);
            }
            (io, tx)
        }

        fn send(&self, msg: Message, fill: bool) {
            self.input.set(Some((Some(Ok(msg)), fill)));
        }

        fn poll_frame(&self, method: &'static str) -> Poll<Result<(), axum::Error>> {
            self.sink_calls.borrow_mut().push(method);
            match self.flush_gate.get() {
                Some(Ok(limit)) if self.frames.borrow().len() > limit => Poll::Pending,
                Some(Err(())) => Poll::Ready(Err(axum::Error::new("write error"))),
                _ => Poll::Ready(Ok(())),
            }
        }
    }

    impl Sink<Message> for &Fixture {
        type Error = axum::Error;

        fn poll_ready(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
            self.poll_frame("poll_ready")
        }

        fn start_send(self: Pin<&mut Self>, msg: Message) -> Result<(), Self::Error> {
            self.sink_calls.borrow_mut().push("start_send");
            self.frames.borrow_mut().push(msg);
            Ok(())
        }

        fn poll_flush(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
            self.poll_frame("poll_flush")
        }

        fn poll_close(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
            self.poll_frame("poll_close")
        }
    }

    fn source(events: &Events) -> impl Fn(String, String, Option<u64>) -> Ready<AttachResult> + '_ {
        move |subscription_id, connection_id, _| {
            if connection_id == "gone" {
                return ready(Err(DetachReason::ConnectionGone));
            }
            let initial_msg = ServerMsg::Replay {
                subscription_id,
                connection_id,
                events: vec![envelope(1)],
                high_water_seq: 1,
            };
            let outcome = ws_attach::AttachOutcome {
                initial_msg,
                receiver: events.subscribe(),
            };
            ready(Ok((outcome, Arc::default())))
        }
    }

    fn envelope(seq: u64) -> Arc<EventEnvelope> {
        Arc::new(EventEnvelope {
            seq,
            connection_id: "sub".into(),
            payload: AcpEvent::SelectorsReady,
        })
    }

    fn command(action: &str, id: &str) -> Message {
        let payload = json!({"action":action, "connection_id":id, "subscription_id":id});
        Message::Text(payload.to_string().into())
    }

    fn frame(message: &Message) -> Value {
        serde_json::from_str(message.to_text().unwrap()).unwrap()
    }

    async fn pump(io: &mut (impl Future<Output = ()> + Unpin), polls: usize) {
        for _ in 0..polls {
            assert!(poll!(&mut *io).is_pending());
        }
    }

    #[tokio::test]
    async fn outbound_fifo_progresses_when_queue_full() {
        for (input, reply) in [
            (json!({"action": "ping"}), json!({"type": "pong"})),
            (
                json!({"action": "attach", "connection_id": "sub", "subscription_id": "replay-sub"}),
                json!({
                    "type": "replay",
                    "connection_id": "sub",
                    "subscription_id": "replay-sub",
                    "events": [{"seq": 1, "connection_id": "sub", "type": "selectors_ready"}],
                    "high_water_seq": 1,
                }),
            ),
            (
                json!({"action": "attach", "connection_id": "gone", "subscription_id": "missing"}),
                json!({
                    "type": "detached",
                    "subscription_id": "missing",
                    "reason": "connection_gone",
                }),
            ),
        ] {
            let f = Fixture::default();
            let events = Events::new(4);
            f.send(Message::Text(input.to_string().into()), true);
            let (mut io, _) = f.open(&events, false).await;
            pump(&mut io, 4).await;
            f.global.send("legacy", &[1]).unwrap();
            pump(&mut io, 2).await;
            let actual: Vec<_> = f.frames.borrow().iter().map(frame).collect();
            assert_eq!(
                actual,
                [
                    json!({"channel": "__ready__", "payload": null}),
                    json!({"type": "detached", "subscription_id": "queued", "reason": "lagged"}),
                    reply,
                    json!({"channel": "legacy", "payload": [1]}),
                ],
                "full FIFO prevented an ordered reply"
            );
        }
    }

    #[tokio::test]
    async fn reattach_and_detach_stop_old_forwarder_before_initial() {
        let events = Events::new(4);
        let source = source(&events);
        let (tx, mut rx) = mpsc::channel(3);
        let cleanup = mpsc::channel(1).0;
        let mut subs = HashMap::from([("sub".into(), dummy_sub(1).await)]);
        tokio::task::yield_now().await;
        let mut epoch = 1;
        let old_frame = ServerMsg::Event {
            subscription_id: "sub".into(),
            envelope: envelope(1),
        };
        tx.try_send(old_frame).unwrap();
        for action in ["attach", "detach"] {
            let input = command(action, "sub");
            let msg = serde_json::from_str(input.to_text().unwrap()).unwrap();
            let stopped = subs["sub"].handle.abort_handle();
            let queued = rx.len();
            let work = handle_client_msg(msg, &source, &tx, &cleanup, &mut subs, &mut epoch);
            let mut work = Box::pin(work);
            assert!(poll!(&mut work).is_pending(), "old task did not join");
            assert_eq!(rx.len(), queued);
            work.await;
            assert!(stopped.is_finished());
            if action == "attach" {
                apply_cleanup_signal(&mut subs, "sub", 1);
                assert_eq!(subs["sub"].epoch, 2);
                let mut take = || serde_json::to_value(rx.try_recv().unwrap()).unwrap();
                assert_eq!(take()["envelope"]["seq"], 1);
                assert_eq!(take()["type"], "replay");
                events.send(envelope(2)).unwrap();
                tokio::task::yield_now().await;
                assert_eq!(take()["envelope"]["seq"], 2);
            }
        }
        assert!(subs.is_empty());
        assert_eq!(events.receiver_count(), 0);
    }

    #[tokio::test(start_paused = true)]
    async fn shutdown_flushes_once_with_shared_deadline() {
        for limit in [None, Some(0), Some(1)] {
            let f = Fixture::default();
            let events = Events::new(4);
            let (mut io, tx) = f.open(&events, true).await;
            f.sink_calls.borrow_mut().clear();
            f.shutdown.trigger();
            pump(&mut io, 1).await;
            // The next send's poll_ready could also flush the old frame.
            assert_eq!(f.sink_calls.borrow().as_slice(), ["poll_flush"]);
            assert!(tx.is_closed(), "shutdown left outbound open");
            tokio::task::yield_now().await;
            assert_eq!(events.receiver_count(), 0);
            assert_eq!(f.frames.borrow().len(), 3);
            advance(Duration::from_millis(250)).await;
            f.flush_gate.set(limit.map(|extra| Ok(2 + extra)));
            pump(&mut io, if limit.is_none() { 2 } else { 1 }).await;
            if limit.is_some() {
                advance(Duration::from_millis(49)).await;
                pump(&mut io, 1).await;
                advance(Duration::from_millis(2)).await;
            }
            assert!(poll!(&mut io).is_ready(), "shutdown exceeded 300 ms");
            let frames = &f.frames.borrow()[2..];
            assert_eq!(frame(&frames[0])["subscription_id"], "b");
            let notice =
                |id| json!({"type":"detached", "subscription_id":id, "reason":"server_shutdown"});
            if let Some(limit) = limit {
                assert_eq!(frames.len(), limit + 1);
                if limit == 1 {
                    assert!([notice("a"), notice("b")].contains(&frame(&frames[1])));
                }
            } else {
                assert_eq!(frames.len(), 4);
                for id in ["a", "b"] {
                    assert!(frames[1..3].iter().map(frame).any(|m| m == notice(id)));
                }
                assert!(matches!(frames[3], Message::Close(None)));
            }
        }
    }

    #[tokio::test]
    async fn peer_close_and_write_error_exit_and_abort_subscriptions() {
        for (input, write_error) in [
            (Some(Ok(Message::Close(None))), false),
            (None, false),
            (Some(Err(axum::Error::new("read error"))), false),
            (Some(Ok(command("attach", "pending"))), true),
        ] {
            let f = Fixture::default();
            let events = Events::new(4);
            let (mut io, tx) = f.open(&events, true).await;
            f.input.set(Some((input, write_error)));
            if write_error {
                pump(&mut io, 1).await;
                assert_eq!((tx.capacity(), events.receiver_count()), (0, 3));
                f.flush_gate.set(Some(Err(())));
            }
            assert!(poll!(&mut io).is_ready(), "terminal I/O stayed pending");
            assert!(tx.is_closed());
            tokio::task::yield_now().await;
            assert_eq!(events.receiver_count(), 0);
            assert_eq!(f.frames.borrow().len(), 3);
        }
    }

    /// Build an ActiveSubscription wrapping a no-op spawned task. The
    /// JoinHandle is real so abort() in cleanup paths is realistic.
    async fn dummy_sub(epoch: u64) -> ActiveSubscription {
        let handle = tokio::spawn(async {
            // Park forever; aborted by cleanup paths or dropped at test end.
            std::future::pending::<()>().await;
        });
        ActiveSubscription { handle, epoch }
    }

    #[tokio::test]
    async fn cleanup_signal_with_matching_epoch_removes_entry() {
        let mut subs = HashMap::new();
        subs.insert("sub-A".to_string(), dummy_sub(1).await);

        apply_cleanup_signal(&mut subs, "sub-A", 1);

        assert!(!subs.contains_key("sub-A"));
    }

    #[tokio::test]
    async fn cleanup_signal_with_stale_epoch_keeps_fresh_handle() {
        // Simulate the race: old forwarder exited with epoch=1; client
        // re-attached and a new forwarder was spawned with epoch=2 in the
        // same map slot. The old cleanup signal must NOT remove the fresh
        // handle, otherwise the new forwarder is orphaned.
        let mut subs = HashMap::new();
        let fresh = dummy_sub(2).await;
        subs.insert("sub-A".to_string(), fresh);

        apply_cleanup_signal(&mut subs, "sub-A", 1);

        assert!(
            subs.contains_key("sub-A"),
            "stale cleanup must not evict the freshly re-attached handle"
        );
        assert_eq!(subs.get("sub-A").unwrap().epoch, 2);
    }

    #[tokio::test]
    async fn cleanup_signal_for_unknown_sub_id_is_noop() {
        let mut subs = HashMap::new();
        subs.insert("other".to_string(), dummy_sub(1).await);

        apply_cleanup_signal(&mut subs, "missing", 1);

        assert!(subs.contains_key("other"));
    }
}
