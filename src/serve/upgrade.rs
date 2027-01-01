//! The four sockets this server will upgrade a request to, and the helpers
//! that admit them: live reload, an EUI session, a LiveView, and the
//! application's own `websocket_routes`.
//!
//! Lifted out of `handle_hyper_request` whole. It is a move and not a merge
//! for a security reason worth stating twice: the same-origin gate in
//! `handle_hyper_request` tests `!is_upgrade_request(&req)` *precisely so this
//! branch runs ungated*, and each of the four sub-branches compensates with
//! its own `websocket_origin_allowed`. Those checks travel with their
//! branches; nothing here has been folded together, and the gate that lets
//! them through is not touched.
//!
//! `websocket_origin_allowed` itself stays in `serve::mod`: the `/__livereload`
//! SSE endpoint calls it too, and it is not a property of upgrading.
//!
//! Not here: `handle_websocket_event`, which takes `&mut Interpreter` and runs
//! on a *worker* thread. Dispatching an event is a different concern from
//! accepting the socket it arrives on.

use std::collections::HashMap;
use std::future::poll_fn;
use std::net::SocketAddr;
use std::pin::pin;
use std::sync::Arc;
use std::task::{ready, Context, Poll};
use std::time::Duration;

use bytes::Bytes;
use crossbeam_channel as channel;
use futures_util::{Sink, SinkExt, Stream, StreamExt};
use hyper::body::Incoming;
use hyper::{Request, Response, StatusCode};
use tokio::sync::{broadcast, oneshot};

use crate::interpreter::builtins::session::{parse_cookie_pairs, session_id_from_cookie_pairs};
use crate::live::socket::{
    extract_session_id as extract_live_session_id, handle_live_connection, liveview_instance_id,
    sanitize_mount_id,
};

use super::tenant::TenantCell;
use super::worker_pool::WsTurns;
use super::{
    box_full, full, header_str, server_constants, LiveViewEventData, ResponseBody,
    WebSocketConnection, WebSocketContext, WebSocketEventData, WebSocketRegistry, WsMailbox,
    WsPayload,
};

/// What a session gives its writer. An `Err` ends the connection.
type Outgoing = Result<tungstenite::Message, tungstenite::Error>;

/// The most messages one write takes, so that a sender that never stops does
/// not hold back those it has already sent.
const WRITTEN_TOGETHER: usize = 64;

/// Writes the messages `next` gives until it ends, or the connection does.
/// Those that wait behind another leave with it: a client that sends sixteen
/// messages at once gets its sixteen answers for one system call. A message
/// alone leaves at once.
///
/// A message goes from the channel to the socket without a stop here: an
/// `async` loop over `recv` keeps room for two of them in the task of every
/// connection.
async fn write_as_they_come<S>(
    socket: &mut S,
    mut next: impl FnMut(&mut Context<'_>) -> Poll<Option<Outgoing>>,
) where
    S: Sink<tungstenite::Message> + Unpin,
{
    let mut room = WRITTEN_TOGETHER;
    let mut over = false;
    poll_fn(|cx| loop {
        if room > 0 {
            if ready!(socket.poll_ready_unpin(cx)).is_err() {
                return Poll::Ready(());
            }
            match next(cx) {
                Poll::Ready(Some(Ok(message))) => {
                    if socket.start_send_unpin(message).is_err() {
                        return Poll::Ready(());
                    }
                    room -= 1;
                    continue;
                }
                Poll::Ready(_) => over = true,
                Poll::Pending if room == WRITTEN_TOGETHER => return Poll::Pending,
                Poll::Pending => {}
            }
            // What comes now waits for this write, in the channel: a client
            // that does not read is told from there.
            room = 0;
        }
        if ready!(socket.poll_flush_unpin(cx)).is_err() || over {
            return Poll::Ready(());
        }
        room = WRITTEN_TOGETHER;
    })
    .await
}

/// Every socket the binary knows how to open. Called only for a request that
/// `hyper_tungstenite::is_upgrade_request` already accepted, and every path
/// through it returns — an upgrade request for an unknown path is a 404 here,
/// never a fall-through to route matching.
pub(super) async fn handle(
    mut req: Request<Incoming>,
    path: &str,
    // Read only by the EUI session arm: with the `eui` feature off there is
    // no arm here that looks at a query string.
    #[cfg_attr(not(feature = "eui"), allow(unused_variables))] raw_query: Option<&str>,
    peer_addr: SocketAddr,
    reload_tx: Option<&broadcast::Sender<()>>,
    ws_turns: &WsTurns,
    lv_event_tx: &channel::Sender<LiveViewEventData>,
) -> Result<Response<ResponseBody>, hyper::Error> {
    // Handle live reload WebSocket endpoint
    if path == "/__livereload_ws" {
        if !super::websocket_origin_allowed_from(req.headers(), peer_addr.ip()) {
            return Ok(forbidden_websocket_origin_response());
        }
        if let Some(tx) = reload_tx {
            return super::live_reload_ws::handle_live_reload_websocket(req, tx.subscribe())
                .await
                .map(box_full);
        } else {
            // Live reload disabled
            return Ok(Response::builder()
                .status(StatusCode::NOT_FOUND)
                .body(full(Bytes::from("Live reload is disabled")))
                .unwrap());
        }
    }

    // EUI session socket: binary frames, one component per path. Same
    // registry and worker channel as LiveView; only the wire differs.
    #[cfg(feature = "eui")]
    if let Some(component) = path.strip_prefix("/_eui/session/") {
        if !super::websocket_origin_allowed_from(req.headers(), peer_addr.ip()) {
            return Ok(forbidden_websocket_origin_response());
        }
        let component = component.trim_end_matches('/').to_string();
        let cookies = req
            .headers()
            .get("cookie")
            .map(|v| v.to_str().unwrap_or(""));
        let session_id = extract_live_session_id(cookies);
        // `router_eui(..., {"session": "required"})`: no session cookie,
        // no socket. A cookie-less upgrade gets a synthetic `sess-*` id
        // and would run `connect` as nobody; a component that declared
        // it needs someone is refused before that.
        if super::eui::session_required(&component) && session_id.starts_with("sess-") {
            return Ok(Response::builder()
                .status(StatusCode::UNAUTHORIZED)
                .body(full(Bytes::from("this component needs a session")))
                .unwrap());
        }
        let slot = match admit_websocket(peer_addr.ip(), req.headers()) {
            Ok(slot) => slot,
            Err(refused) => return Ok(*refused),
        };
        // Same registry as LiveView, same reaper — an application that
        // only ever serves EUI used to keep every instance it ever made.
        start_liveview_reaper();
        // 01 §2.7: an island is addressed by a path *with a query* —
        // `?for=1042` is how two regions of one component tell the
        // application which of them is being rendered. It reaches
        // `connect` as ordinary params.
        return super::eui::session::upgrade(
            req,
            component,
            raw_query.map(str::to_string),
            session_id,
            lv_event_tx.clone(),
            slot,
        );
    }

    // Handle LiveView WebSocket endpoint
    if path == "/live/socket" || path.starts_with("/live/socket/") {
        if !super::websocket_origin_allowed_from(req.headers(), peer_addr.ip()) {
            return Ok(forbidden_websocket_origin_response());
        }

        // Extract component name from path
        let component = if path == "/live/socket" {
            "counter".to_string()
        } else {
            path.trim_start_matches("/live/socket/")
                .trim_end_matches("/socket")
                .to_string()
        };

        // An EUI component lives on its own binary socket, where every
        // event is checked against the tree the client was last sent
        // before it becomes a handler call. `router_eui` registers the
        // handler in the same registry this socket reads, so the
        // component used to be reachable here too — with a JSON event
        // naming any handler event and carrying whatever `params` and
        // `props` the client cared to write. Not a LiveView; not here.
        #[cfg(feature = "eui")]
        if super::eui::is_eui_component(&component) {
            return Ok(Response::builder()
                .status(StatusCode::NOT_FOUND)
                .body(full(Bytes::from("no such LiveView component")))
                .unwrap());
        }

        // Extract session ID from cookies
        let cookies = req
            .headers()
            .get("cookie")
            .map(|v| v.to_str().unwrap_or(""));
        let session_id = extract_live_session_id(cookies);
        let room = req
            .uri()
            .query()
            .and_then(|q| {
                q.split('&').find_map(|pair| {
                    let (key, value) = pair.split_once('=')?;
                    (key == "room").then_some(value)
                })
            })
            .and_then(sanitize_mount_id)
            // Rooms are opt-in per component (`live_rooms("desk")` in
            // routes.sl). Undeclared, `?room=` is ignored and the socket
            // gets its own per-session instance, which is what an
            // unshared component always meant.
            .filter(|_| {
                let allowed = crate::live::socket::is_room_component(&component);
                if !allowed {
                    eprintln!(
                        "[LiveView] ignoring ?room= for component {component:?}: not declared \
                         room-shareable (add live_rooms({component:?}) to config/routes.sl)"
                    );
                }
                allowed
            });
        // What `connect` tells the handler: the mount URL's query, and the
        // room once accepted (see `connect_params`).
        let connect_params =
            crate::live::socket::connect_params(req.uri().query(), room.as_deref());

        start_liveview_reaper();

        // The same admission every socket gets; the slot lives as long
        // as the connection task below.
        let slot = match admit_websocket(peer_addr.ip(), req.headers()) {
            Ok(slot) => slot,
            Err(refused) => return Ok(*refused),
        };

        // Perform the WebSocket upgrade
        let ws_config = default_websocket_config();
        let (response, websocket) = match hyper_tungstenite::upgrade(&mut req, Some(ws_config)) {
            Ok(result) => result,
            Err(e) => {
                eprintln!("[LiveView] Upgrade error: {}", e);
                return Ok(Response::builder()
                    .status(StatusCode::BAD_REQUEST)
                    .body(full(Bytes::from(format!("WebSocket upgrade error: {}", e))))
                    .unwrap());
            }
        };

        // The connection itself outlives this request; the handshake
        // completes inside it. See `liveview_connection_loop`.
        super::tenant::spawn(liveview_connection_loop(
            websocket,
            slot,
            component,
            session_id,
            room,
            connect_params,
            lv_event_tx.clone(),
        ));

        return Ok(box_full(response));
    }

    // Check if there's a WebSocket route for this path
    if let Some((_, path_params)) = crate::serve::websocket::match_websocket_route(path) {
        // Get the global WebSocket registry
        let ws_registry = crate::serve::websocket::get_ws_registry();
        handle_websocket_upgrade(
            req,
            ws_registry,
            path.to_string(),
            path_params,
            ws_turns.clone(),
            peer_addr.ip(),
        )
        .await
    } else {
        // No WebSocket route found
        Ok(Response::builder()
            .status(StatusCode::NOT_FOUND)
            .body(full(Bytes::from("WebSocket endpoint not found")))
            .unwrap())
    }
}

/// One LiveView socket, for as long as it is open.
///
/// Spawned by `handle` and outliving the request that made it: the handshake
/// finishes here, then client events are forwarded to a worker and the
/// worker's messages back to the wire.
async fn liveview_connection_loop(
    websocket: hyper_tungstenite::HyperWebsocket,
    // Held for the life of the connection; dropping it frees the admission
    // slot on every exit path below, handshake failure included.
    _slot: crate::serve::websocket::WsConnectionSlot,
    component: String,
    session_id: String,
    room: Option<String>,
    connect_params: serde_json::Value,
    lv_event_tx: channel::Sender<LiveViewEventData>,
) {
    match websocket.await {
        Ok(stream) => {
            liveview_session(
                stream,
                component,
                session_id,
                room,
                connect_params,
                lv_event_tx,
            )
            .await
        }
        Err(e) => eprintln!("[LiveView] WebSocket handshake error: {}", e),
    }
}

/// [`liveview_connection_loop`] once the socket is open.
async fn liveview_session<S>(
    mut stream: tokio_tungstenite::WebSocketStream<S>,
    component: String,
    session_id: String,
    room: Option<String>,
    connect_params: serde_json::Value,
    lv_event_tx: channel::Sender<LiveViewEventData>,
) where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + 'static,
{
    // Create async channel for LiveView messages
    let (tx, rx) = async_channel::bounded::<Result<tungstenite::Message, tungstenite::Error>>(32);
    let tx_arc = Arc::new(tx);

    // Initialize the LiveView connection
    let liveview_id = liveview_instance_id(&session_id, &component, room.as_deref());
    // Kept for the event sites below: `handle_live_connection` takes
    // ownership, and a room instance's own session is the creator's,
    // not this socket's.
    let socket_session = session_id.clone();
    handle_live_connection(component.clone(), session_id, tx_arc.clone(), room);

    // Fire a synthetic `connect` event so user handlers can seed
    // initial state and request a tick interval. We fire-and-forget
    // here — the worker still posts a response, but no one needs to
    // await it (the receiver gets dropped).
    //
    // Queued for certain, or the socket is closed: a component whose
    // `connect` never ran has none of the state its events count on, and the
    // client's reconnection is what runs it.
    if crate::live::socket::get_liveview_handler(&component).is_some() {
        let (response_tx, _response_rx) = oneshot::channel();
        let connect = LiveViewEventData {
            liveview_id: liveview_id.clone(),
            component: component.clone(),
            event: "connect".to_string(),
            params: connect_params,
            sender_session: Some(socket_session.clone()),
            response_tx,
        };
        if !enqueue_event(&lv_event_tx, connect).await {
            eprintln!("[LiveView] realtime queue saturated, closing {liveview_id}");
            detach_liveview(&liveview_id, &tx_arc);
            let again = tungstenite::protocol::CloseFrame {
                code: tungstenite::protocol::frame::coding::CloseCode::Again,
                reason: "server busy".into(),
            };
            // ignored: the client may be gone already
            let _ = stream.close(Some(again)).await;
            return;
        }
    }

    // Split the WebSocket stream
    let (mut ws_write, mut ws_read) = stream.split();

    // Spawn task to forward messages from channel to WebSocket
    let write_task = super::tenant::spawn(async move {
        let mut rx = pin!(rx);
        write_as_they_come(&mut ws_write, |cx| rx.as_mut().poll_next(cx)).await;
    });

    // Handle incoming messages (events from client)
    let liveview_id_owned = liveview_id.clone();
    while let Some(msg_result) = ws_read.next().await {
        match msg_result {
            Ok(msg) => {
                if msg.is_close() {
                    break;
                }
                if msg.is_text() {
                    if let Ok(text) = msg.to_text() {
                        // Parse the event message
                        if let Ok(parsed) = serde_json::from_str::<serde_json::Value>(text) {
                            let event_type =
                                parsed.get("type").and_then(|v| v.as_str()).unwrap_or("");
                            let liveview_id = parsed
                                .get("liveview_id")
                                .and_then(|v| v.as_str())
                                .map(|s| s.to_string());
                            let event_name = parsed
                                .get("event")
                                .and_then(|v| v.as_str())
                                .map(|s| s.to_string());
                            let params = parsed
                                .get("params")
                                .cloned()
                                .unwrap_or(serde_json::json!({}));

                            if event_type == "event" {
                                // Dispatch against *this* socket's
                                // instance. A client naming another id
                                // would otherwise drive a component
                                // whose `connect` never ran — or, with a
                                // known session id, another user's view.
                                if !addressed_to_this_socket(
                                    liveview_id.as_deref(),
                                    &liveview_id_owned,
                                ) {
                                    continue;
                                }
                                {
                                    let id = liveview_id_owned.clone();
                                    if let Some(event) = event_name {
                                        // Send event to worker thread for controller dispatch
                                        let (response_tx, response_rx) = oneshot::channel();
                                        let event_data = LiveViewEventData {
                                            liveview_id: id.clone(),
                                            component: component.clone(),
                                            event: event.clone(),
                                            params,
                                            sender_session: Some(socket_session.clone()),
                                            response_tx,
                                        };

                                        // try_send, like every other
                                        // enqueue site: a blocking send
                                        // parks a tokio worker thread
                                        // when the pool is saturated.
                                        if lv_event_tx.try_send(event_data).is_ok() {
                                            // Wait for response (with timeout)
                                            match tokio::time::timeout(
                                                std::time::Duration::from_secs(
                                                    super::server_constants::HEARTBEAT_TIMEOUT_SECS,
                                                ),
                                                response_rx,
                                            )
                                            .await
                                            {
                                                Ok(Ok(Ok(()))) => {
                                                    // Event handled successfully
                                                }
                                                Ok(Ok(Err(e))) => {
                                                    eprintln!("[LiveView] Event error: {}", e);
                                                }
                                                Ok(Err(_)) => {
                                                    eprintln!("[LiveView] Response channel closed");
                                                }
                                                Err(_) => {
                                                    eprintln!(
                                                        "[LiveView] Event handling timed out"
                                                    );
                                                }
                                            }
                                        }
                                    }
                                }
                            } else if event_type == "heartbeat" {
                                // `send` here returns a future that was
                                // dropped, so the ack was never actually
                                // written. `try_send` is non-blocking and
                                // the enum owns the wire shape.
                                if let Ok(ack) = serde_json::to_string(
                                    &crate::live::view::ServerMessage::HeartbeatAck,
                                ) {
                                    let _ = tx_arc.try_send(Ok(tungstenite::Message::text(ack)));
                                }
                            } else if event_type == "resync" {
                                // The client lost its shadow copy (or a splice
                                // failed to apply): replay the last full render
                                // so it can rebuild without resetting server state.
                                if addressed_to_this_socket(
                                    liveview_id.as_deref(),
                                    &liveview_id_owned,
                                ) {
                                    use crate::live::view::{live_registry, ServerMessage};
                                    let id = liveview_id_owned.clone();
                                    if let Some(instance) = live_registry().get(&id) {
                                        let _ = live_registry().send(
                                            &id,
                                            ServerMessage::Render {
                                                html: instance.last_html,
                                                liveview_id: id.clone(),
                                            },
                                        );
                                    }
                                }
                            }
                        }
                    }
                }
            }
            Err(_) => {
                break;
            }
        }
    }

    write_task.abort();
    detach_liveview(&liveview_id, &tx_arc);
}

/// A LiveView socket is over. Other tabs may still be attached to its
/// instance, which then goes on.
fn detach_liveview(
    liveview_id: &str,
    sender: &Arc<async_channel::Sender<Result<tungstenite::Message, tungstenite::Error>>>,
) {
    if crate::live::view::live_registry().drop_sender(liveview_id, sender) {
        crate::live::socket::cancel_tick_task(liveview_id);
        // Asked again: a tab may have attached since, and its instance must
        // not go to the reaper.
        crate::live::view::live_registry().detach_unless_held(liveview_id);
    }
}

/// Handle WebSocket upgrade request.
async fn handle_websocket_upgrade(
    mut req: Request<Incoming>,
    ws_registry: Arc<WebSocketRegistry>,
    path: String,
    path_params: HashMap<String, String>,
    ws_turns: WsTurns,
    peer: std::net::IpAddr,
) -> Result<Response<ResponseBody>, hyper::Error> {
    // Check if this is a valid WebSocket upgrade request
    if !hyper_tungstenite::is_upgrade_request(&req) {
        return Ok(Response::builder()
            .status(StatusCode::BAD_REQUEST)
            .body(full(Bytes::from("Not a WebSocket upgrade request")))
            .unwrap());
    }

    if !super::websocket_origin_allowed_from(req.headers(), peer) {
        return Ok(forbidden_websocket_origin_response());
    }

    // Capture the socket's identity from the upgrade request. This is the only
    // point where cookies and headers exist — after the upgrade the connection
    // is a raw frame stream — so anything a handler needs to know about *who*
    // is connected has to be taken now.
    let ws_context = Arc::new(build_websocket_context(
        req.uri(),
        req.headers(),
        path_params,
        &peer.to_string(),
    ));

    // Admission control before the upgrade: every accepted socket costs a tokio
    // task, a 32-slot channel and a registry entry, none of which were bounded.
    let connection_slot = match admit_websocket(peer, req.headers()) {
        Ok(slot) => slot,
        Err(refused) => return Ok(*refused),
    };

    // The subprotocol the client asked for, answered back: a browser that offers
    // `Sec-WebSocket-Protocol` (Action Cable sends `actioncable-v1-json`) fails
    // the handshake unless the response names one of them. The application's
    // handler speaks whatever it speaks; the first one offered is taken.
    let subprotocol = first_subprotocol(req.headers());

    // Perform the WebSocket upgrade
    let ws_config = default_websocket_config();
    let (mut response, websocket) = match hyper_tungstenite::upgrade(&mut req, Some(ws_config)) {
        Ok(result) => result,
        Err(e) => {
            eprintln!("[WS] Upgrade error: {}", e);
            return Ok(Response::builder()
                .status(StatusCode::BAD_REQUEST)
                .body(full(Bytes::from(format!("WebSocket upgrade error: {}", e))))
                .unwrap());
        }
    };

    if let Some(protocol) = subprotocol {
        response
            .headers_mut()
            .insert(hyper::header::SEC_WEBSOCKET_PROTOCOL, protocol);
    }

    // Spawn a task to handle the WebSocket connection, on the runtime that
    // hears from the network when a message is there.
    let ws_registry = ws_registry.clone();
    let path = path.clone();

    let home = super::worker_io::Home::of(&req);
    let _spawns_there = home.enter();
    super::tenant::spawn(async move {
        // Held for the life of the connection; dropping it frees the slot on
        // every exit path below, handshake failure included.
        let _connection_slot = connection_slot;

        // Wait for the WebSocket handshake to complete
        let stream = match websocket.await {
            Ok(ws) => ws,
            Err(e) => {
                eprintln!("[WS] WebSocket handshake error: {}", e);
                return;
            }
        };

        // Split the WebSocket stream into read and write halves
        let (mut ws_write, mut ws_read) = stream.split();

        // Create connection in registry
        let (ws_tx, mut ws_rx) =
            tokio::sync::mpsc::channel::<Result<tungstenite::Message, tungstenite::Error>>(32);
        let connection = WebSocketConnection::new(Arc::new(ws_tx));
        let connection_id = connection.id;
        let outbox = connection.outbox.clone();

        ws_registry.register(connection).await;

        // What this socket sends is handled in this order, one at a time.
        let mailbox = WsMailbox::new();

        // Send connect event
        let connect_event = WebSocketEventData {
            path: path.clone(),
            connection_id,
            event_type: "connect".to_string(),
            message: None,
            channel: None,
            context: ws_context.clone(),
            outbox: outbox.clone(),
        };
        if !post_event(&mailbox, &ws_turns, connect_event, None).await {
            eprintln!("[WS] realtime queue saturated, dropping connection {connection_id}");
            ws_registry.unregister(&connection_id).await;
            return;
        }

        let mut rate_limiter = crate::serve::websocket::WsRateLimiter::from_config();

        // Spawn task to forward messages from channel to WebSocket
        let write_task = super::tenant::spawn(async move {
            write_as_they_come(&mut ws_write, |cx| ws_rx.poll_recv(cx)).await;
        });

        // Handle incoming messages
        loop {
            let msg_result = tokio::select! {
                next = ws_read.next() => match next {
                    Some(msg_result) => msg_result,
                    None => break,
                },
                // No close frame: the peer is not reading, so it would only
                // wait behind the rest. Dropping both halves of the stream
                // closes the socket.
                () = outbox.cut_off() => {
                    eprintln!("[WS] connection {connection_id} is not reading, closing");
                    write_task.abort();
                    break;
                }
            };
            match msg_result {
                Ok(msg) => {
                    let payload = match msg {
                        tungstenite::Message::Close(_) => break,
                        tungstenite::Message::Text(text) if text.len() > KEPT_IN_PLACE => {
                            Some(WsPayload::Text(text.as_str().into()))
                        }
                        tungstenite::Message::Text(text) => Some(WsPayload::Text(text)),
                        tungstenite::Message::Binary(bytes) if bytes.len() > KEPT_IN_PLACE => {
                            Some(WsPayload::Binary(Bytes::copy_from_slice(&bytes)))
                        }
                        tungstenite::Message::Binary(bytes) => Some(WsPayload::Binary(bytes)),
                        _ => None,
                    };
                    if let Some(payload) = payload {
                        // Per-connection budget: one socket must not be able to
                        // monopolise the shared realtime queue.
                        if !rate_limiter.allow() {
                            eprintln!(
                                "[WS] connection {connection_id} exceeded its message rate, closing"
                            );
                            break;
                        }
                        let size = match &payload {
                            WsPayload::Text(text) => text.len(),
                            WsPayload::Binary(bytes) => bytes.len(),
                        };
                        let msg_event = WebSocketEventData {
                            path: path.clone(),
                            connection_id,
                            event_type: "message".to_string(),
                            message: Some(payload),
                            channel: None,
                            context: ws_context.clone(),
                            outbox: outbox.clone(),
                        };
                        if !post_event(&mailbox, &ws_turns, msg_event, Some(size)).await {
                            eprintln!(
                                "[WS] realtime queue saturated, closing connection {connection_id}"
                            );
                            break;
                        }
                    }
                }
                Err(_) => {
                    break;
                }
            }
        }

        // Send disconnect event
        let disconnect_event = WebSocketEventData {
            path: path.clone(),
            connection_id,
            event_type: "disconnect".to_string(),
            message: None,
            channel: None,
            context: ws_context.clone(),
            outbox: outbox.clone(),
        };
        post_event(&mailbox, &ws_turns, disconnect_event, None).await;

        ws_registry.unregister(&connection_id).await;
        write_task.abort();
    });

    // Return the upgrade response directly
    Ok(box_full(response))
}

/// Snapshot the identity of an upgrading WebSocket: session, headers, query,
/// peer.
fn build_websocket_context(
    uri: &hyper::Uri,
    headers: &hyper::HeaderMap,
    path_params: HashMap<String, String>,
    peer_ip: &str,
) -> WebSocketContext {
    let cookie_pairs = parse_cookie_pairs(header_str(headers, "cookie"));
    let session_id = session_id_from_cookie_pairs(&cookie_pairs);

    let header_pairs: Vec<(String, String)> = headers
        .iter()
        .filter_map(|(name, value)| {
            value
                .to_str()
                .ok()
                .map(|v| (name.as_str().to_ascii_lowercase(), v.to_string()))
        })
        .collect();

    let query: Vec<(String, String)> = uri
        .query()
        .map(crate::interpreter::builtins::server::parse_query_pairs)
        .unwrap_or_default();
    // Later pairs win when these become a hash.
    let mut params = query.clone();
    params.extend(path_params);

    WebSocketContext {
        session_id,
        headers: header_pairs,
        query,
        params,
        peer_ip: peer_ip.to_string(),
    }
}

/// Take a connection slot for a socket about to be upgraded, or the response
/// that refuses it. The one gate for every kind of socket — `/ws/*`, LiveView
/// and EUI — since each costs the same task, queue and registry entry; the
/// caps are `SOLI_WS_MAX_CONNECTIONS` and `SOLI_WS_MAX_CONNECTIONS_PER_IP`.
///
/// The per-IP share is the client's, read through a trusted proxy as the body
/// budget reads it. Keyed on the TCP peer, every user behind the proxy was one
/// "address": a single tab looping on reconnects filled the 64 slots and
/// every other user of the application was refused.
pub(super) fn admit_websocket(
    peer: std::net::IpAddr,
    headers: &hyper::HeaderMap,
) -> Result<crate::serve::websocket::WsConnectionSlot, Box<Response<ResponseBody>>> {
    let client = super::pipeline::forwarded_client_ip(peer, headers);
    crate::serve::websocket::ws_connection_limiter()
        .try_acquire(&client.to_string())
        .map_err(|reason| {
            let (status, message) = match reason {
                crate::serve::websocket::WsAdmission::ServerFull => (
                    StatusCode::SERVICE_UNAVAILABLE,
                    "WebSocket connection limit reached",
                ),
                crate::serve::websocket::WsAdmission::PerIpFull => (
                    StatusCode::TOO_MANY_REQUESTS,
                    "Too many WebSocket connections from this address",
                ),
            };
            Box::new(
                Response::builder()
                    .status(status)
                    .body(full(Bytes::from(message)))
                    .unwrap(),
            )
        })
}

/// Hand a WebSocket or LiveView event to the realtime workers without ever
/// blocking the calling tokio task. False when the queue stayed full.
///
/// The blocking `send()` this replaces was a whole-server denial of service: a
/// few sockets flooding a `/ws/*` route filled the bounded event channel, and
/// every reader task then parked an OS thread of the tokio pool inside
/// `send()`. The interpreter workers drive their DB and HTTP futures with
/// `Handle::block_on` on that same pool, so once its threads were parked
/// nothing could make progress — accepts, HTTP requests and health checks
/// included. `try_send` with an async sleep keeps the thread free; when the
/// queue stays full past the deadline we shed the connection instead.
async fn enqueue_event<T>(tx: &channel::Sender<T>, event: T) -> bool {
    enqueue_with(event, |event| tx.try_send(event)).await
}

/// [`enqueue_event`] for a WebSocket, whose events wait in its own mailbox.
/// `size` as in `Mailbox::try_post`.
#[allow(clippy::result_large_err)] // what did not fit comes back whole
async fn post_event(
    mailbox: &Arc<WsMailbox>,
    turns: &WsTurns,
    event: WebSocketEventData,
    size: Option<usize>,
) -> bool {
    enqueue_with(event, |event| mailbox.try_post(event, size, turns)).await
}

async fn enqueue_with<T>(
    event: T,
    mut try_send: impl FnMut(T) -> Result<(), channel::TrySendError<T>>,
) -> bool {
    // Counted from the first refusal: most events find room at once.
    let mut deadline = None;
    let mut pending = Some(event);
    loop {
        let Some(data) = pending.take() else {
            return false;
        };
        match try_send(data) {
            Ok(()) => return true,
            Err(crossbeam_channel::TrySendError::Full(returned)) => {
                let now = tokio::time::Instant::now();
                let deadline = *deadline.get_or_insert_with(|| {
                    now + Duration::from_secs(server_constants::ws_enqueue_timeout_secs())
                });
                if now >= deadline {
                    return false;
                }
                pending = Some(returned);
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
            Err(crossbeam_channel::TrySendError::Disconnected(_)) => return false,
        }
    }
}

/// What a connection reads at a time, and keeps for it while it is open.
/// tungstenite clears the whole block before each read and takes 128 KiB
/// unless told otherwise. On an echo with 16,384 connections, 4 KiB cost 15 %
/// of the messages against 1 KiB. A longer message gets the room it needs,
/// which the connection then keeps.
const READ_BLOCK: usize = 1024;

/// The longest message handed over where it was read. It is a part of the
/// block, which the connection cannot use again while a message waits in it:
/// eight of these fill one, and a longer one is copied out.
const KEPT_IN_PLACE: usize = READ_BLOCK / 8;

/// SEC-047: tungstenite's default caps are 64 MiB per message and 16 MiB
/// per frame. Combined with the per-connection mpsc channel of 32
/// pending messages, a few hundred connections drip-feeding maximum-size
/// payloads can pin tens of GiB of worker memory. 1 MiB is plenty for
/// live-reload signals, LiveView event payloads, and form-shaped data;
/// large blobs (file uploads, images) belong on HTTP, not WS.
pub(crate) fn default_websocket_config() -> hyper_tungstenite::tungstenite::protocol::WebSocketConfig
{
    hyper_tungstenite::tungstenite::protocol::WebSocketConfig::default()
        .max_message_size(Some(1 << 20))
        .max_frame_size(Some(1 << 20))
        .read_buffer_size(READ_BLOCK)
}

/// The flat 403 every one of the four sockets answers a foreign origin with.
fn forbidden_websocket_origin_response() -> Response<ResponseBody> {
    Response::builder()
        .status(StatusCode::FORBIDDEN)
        .body(full(Bytes::from("Forbidden WebSocket origin")))
        .unwrap()
}

/// Is a client message addressed to the instance this socket owns?
///
/// A message with no `liveview_id` is accepted (it can only mean "mine"); one
/// naming a different instance is dropped — the client has no legitimate reason
/// to address another view, and honouring it would let it drive a component of
/// another session.
fn addressed_to_this_socket(claimed: Option<&str>, own: &str) -> bool {
    match claimed {
        None => true,
        Some(id) if id == own => true,
        Some(id) => {
            eprintln!("[LiveView] ignoring event addressed to {id} from the socket owning {own}");
            false
        }
    }
}

/// Reap LiveView instances whose socket closed (or that idled out). Started on
/// the first LiveView upgrade; `cleanup` is cheap and runs off the hot path.
fn start_liveview_reaper() {
    // One reaper per application: it sweeps that application's LiveView
    // registry, and runs as that tenant so it finds it. A process-wide
    // `OnceLock` here meant no second application could ever get a reaper.
    static STARTED: TenantCell<()> = TenantCell::new();
    if !STARTED.set_once(()) {
        return;
    }
    super::tenant::spawn(async move {
        let mut ticker = tokio::time::interval(std::time::Duration::from_secs(30));
        loop {
            ticker.tick().await;
            crate::live::view::live_registry().cleanup();
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::pin::Pin;

    /// What a socket was given, and where it was flushed.
    #[derive(Default)]
    struct Written(Vec<String>, std::rc::Rc<std::cell::Cell<bool>>);

    impl Sink<tungstenite::Message> for Written {
        type Error = ();

        fn poll_ready(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<Result<(), ()>> {
            Poll::Ready(Ok(()))
        }

        fn start_send(mut self: Pin<&mut Self>, message: tungstenite::Message) -> Result<(), ()> {
            self.0.push(message.to_string());
            Ok(())
        }

        fn poll_flush(mut self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<Result<(), ()>> {
            if self.1.get() {
                return Poll::Pending;
            }
            self.0.push("|".to_string());
            Poll::Ready(Ok(()))
        }

        fn poll_close(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<Result<(), ()>> {
            Poll::Ready(Ok(()))
        }
    }

    /// What is written of `messages`, all of them waiting, before the end.
    async fn written(messages: Vec<Outgoing>) -> Vec<String> {
        let mut socket = Written::default();
        let mut waiting = messages.into_iter();
        write_as_they_come(&mut socket, |_| Poll::Ready(waiting.next())).await;
        socket.0
    }

    /// The messages `0`, `1`… up to `count` of them.
    fn texts(count: usize) -> Vec<Outgoing> {
        let mut all = Vec::new();
        for n in 0..count {
            all.push(Ok(tungstenite::Message::text(n.to_string())));
        }
        all
    }

    #[tokio::test]
    async fn the_messages_that_wait_leave_in_one_write() {
        assert_eq!(written(texts(1)).await, ["0", "|"]);
        assert_eq!(written(texts(3)).await, ["0", "1", "2", "|"]);
    }

    /// A message alone leaves at once: nothing waits for a second one.
    #[tokio::test]
    async fn a_message_alone_does_not_wait_for_another() {
        let mut socket = Written::default();
        let (tx, mut rx) = tokio::sync::mpsc::channel(4);
        {
            let mut writer = pin!(write_as_they_come(&mut socket, |cx| rx.poll_recv(cx)));
            for message in texts(2) {
                assert!(tx.try_send(message).is_ok());
                assert!(futures_util::poll!(writer.as_mut()).is_pending());
            }
        }
        assert_eq!(socket.0, ["0", "|", "1", "|"]);
    }

    /// A client that reads nothing takes no more than the write in progress:
    /// the rest stays in the channel, which is where it is counted.
    #[tokio::test]
    async fn nothing_is_taken_while_a_write_waits() {
        let mut socket = Written::default();
        let stuck = socket.1.clone();
        let (tx, mut rx) = tokio::sync::mpsc::channel(4);
        {
            let mut writer = pin!(write_as_they_come(&mut socket, |cx| rx.poll_recv(cx)));
            stuck.set(true);
            for (n, message) in texts(3).into_iter().enumerate() {
                assert!(tx.try_send(message).is_ok());
                assert!(futures_util::poll!(writer.as_mut()).is_pending());
                assert_eq!(tx.capacity(), 4 - n);
            }
            stuck.set(false);
            assert!(futures_util::poll!(writer.as_mut()).is_pending());
        }
        assert_eq!(socket.0, ["0", "|", "1", "2", "|"]);
    }

    /// A sender that never stops does not hold back what it has sent, and
    /// nothing is lost or moved where a write ends.
    #[tokio::test]
    async fn a_write_ends_even_when_more_waits() {
        let count = WRITTEN_TOGETHER * 2 + 1;
        let written = written(texts(count)).await;
        let mut expected: Vec<_> = (0..count).map(|n| n.to_string()).collect();
        expected.insert(WRITTEN_TOGETHER, "|".to_string());
        expected.insert(WRITTEN_TOGETHER * 2 + 1, "|".to_string());
        expected.push("|".to_string());
        assert_eq!(written, expected);
    }

    #[tokio::test]
    async fn what_was_sent_before_the_end_is_written() {
        let mut messages = texts(3);
        messages.insert(2, Err(tungstenite::Error::ConnectionClosed));
        assert_eq!(written(messages).await, ["0", "1", "|"]);
    }

    /// The writer of a connection holds no message: its task is there for as
    /// long as the connection, used or not.
    #[test]
    fn the_writer_keeps_no_message_of_its_own() {
        let mut socket = Written::default();
        let writer = write_as_they_come(&mut socket, |_| Poll::Ready(None));
        assert!(std::mem::size_of_val(&writer) <= 64);
    }

    /// A reader slower than the writer: every write waits, and all arrives.
    #[tokio::test]
    async fn nothing_is_lost_when_the_socket_is_full() -> Result<(), tungstenite::Error> {
        use tungstenite::protocol::Role;
        let (server, client) = tokio::io::duplex(16);
        let mut server =
            tokio_tungstenite::WebSocketStream::from_raw_socket(server, Role::Server, None).await;
        let mut client =
            tokio_tungstenite::WebSocketStream::from_raw_socket(client, Role::Client, None).await;
        let count = WRITTEN_TOGETHER * 3;
        let mut waiting = texts(count).into_iter();
        let writing = async {
            write_as_they_come(&mut server, |_| Poll::Ready(waiting.next())).await;
            drop(server);
        };
        let reading = async {
            let mut got = Vec::new();
            while got.len() < count {
                match client.next().await {
                    Some(message) => got.push(message?.to_string()),
                    None => break,
                }
            }
            Ok::<_, tungstenite::Error>(got)
        };
        let (got, ()) = tokio::join!(reading, writing);
        let expected: Vec<_> = (0..count).map(|n| n.to_string()).collect();
        assert_eq!(got?, expected);
        Ok(())
    }

    /// With the realtime queue full for good, a LiveView socket is closed: it
    /// used to stay open on a component whose `connect` never ran.
    #[tokio::test(start_paused = true)]
    async fn a_liveview_whose_connect_cannot_be_queued_is_closed() {
        use tungstenite::protocol::Role;
        crate::live::socket::register_liveview_route("queue-full", "counter#handle");
        let (lv_event_tx, _lv_event_rx) = channel::bounded(0);
        let (server, client) = tokio::io::duplex(1 << 16);
        let server =
            tokio_tungstenite::WebSocketStream::from_raw_socket(server, Role::Server, None);
        let session = liveview_session(
            server.await,
            "queue-full".to_string(),
            "a-session".to_string(),
            None,
            serde_json::json!({}),
            lv_event_tx,
        );
        let reading = async {
            let mut client =
                tokio_tungstenite::WebSocketStream::from_raw_socket(client, Role::Client, None)
                    .await;
            client.next().await
        };
        let both = async { tokio::join!(session, reading).1 };
        let got = tokio::time::timeout(std::time::Duration::from_secs(60), both)
            .await
            .unwrap_or(None);
        match got {
            Some(Ok(tungstenite::Message::Close(Some(frame)))) => {
                assert_eq!(u16::from(frame.code), 1013);
            }
            other => panic!("not closed: {other:?}"),
        }
        let id = liveview_instance_id("a-session", "queue-full", None);
        let left = crate::live::view::live_registry().get(&id);
        assert!(left.is_none_or(|instance| instance.senders.is_empty()));
    }

    #[test]
    fn default_websocket_config_caps_message_and_frame_size() {
        // SEC-047: tungstenite's defaults (64 MiB / 16 MiB) are too
        // generous; lock the caps in so a future refactor can't quietly
        // restore them.
        let cfg = default_websocket_config();
        assert_eq!(cfg.max_message_size, Some(1 << 20));
        assert_eq!(cfg.max_frame_size, Some(1 << 20));
        // 128 KiB for each connection otherwise.
        assert_eq!(cfg.read_buffer_size, READ_BLOCK);
    }

    #[test]
    fn behind_a_trusted_proxy_each_client_has_its_own_websocket_share() {
        // Every socket arrives from the proxy's address; one client filling
        // its share must leave the others theirs (one runaway tab used to take
        // all 64 slots, and the whole application answered 429).
        let proxy: std::net::IpAddr = "10.77.0.2".parse().unwrap();
        let from = |client: &str| {
            let mut headers = hyper::HeaderMap::new();
            headers.insert("x-forwarded-for", client.parse().unwrap());
            headers
        };
        let id = super::super::tenant::register(std::env::temp_dir());
        super::super::tenant::scoped(id, || {
            crate::interpreter::builtins::trust_proxy::TRUST_PROXY_ENABLED
                .write(|enabled| *enabled = true);
            let max = server_constants::ws_max_connections_per_ip();
            let runaway: Vec<_> = (0..max)
                .map(|i| {
                    admit_websocket(proxy, &from("198.18.7.1"))
                        .unwrap_or_else(|_| panic!("slot {i} should be admitted"))
                })
                .collect();
            let refused = admit_websocket(proxy, &from("198.18.7.1"))
                .err()
                .expect("the runaway client is over its share");
            assert_eq!(refused.status(), StatusCode::TOO_MANY_REQUESTS);
            assert!(
                admit_websocket(proxy, &from("198.18.7.2")).is_ok(),
                "another client behind the same proxy must still get in"
            );
            drop(runaway);
        });
    }
}

/// The first subprotocol a WebSocket client offered, as a header value, or
/// `None` when it offered none (or an unusable value).
fn first_subprotocol(headers: &hyper::HeaderMap) -> Option<hyper::header::HeaderValue> {
    let offered = headers
        .get(hyper::header::SEC_WEBSOCKET_PROTOCOL)?
        .to_str()
        .ok()?;
    let first = offered.split(',').map(str::trim).find(|p| !p.is_empty())?;
    hyper::header::HeaderValue::from_str(first).ok()
}

#[cfg(test)]
mod subprotocol_tests {
    use super::first_subprotocol;

    #[test]
    fn the_first_offered_subprotocol_is_answered() {
        let mut headers = hyper::HeaderMap::new();
        assert!(first_subprotocol(&headers).is_none());
        headers.insert(
            hyper::header::SEC_WEBSOCKET_PROTOCOL,
            "actioncable-v1-json, actioncable-unsupported"
                .parse()
                .unwrap(),
        );
        assert_eq!(first_subprotocol(&headers).unwrap(), "actioncable-v1-json");
        headers.insert(
            hyper::header::SEC_WEBSOCKET_PROTOCOL,
            " , ".parse().unwrap(),
        );
        assert!(first_subprotocol(&headers).is_none());
    }
}
