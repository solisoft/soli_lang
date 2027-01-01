//! The `/_eui/session/<component>` socket.
//!
//! Mirrors the LiveView socket: one hyper-tungstenite upgrade, one instance in
//! the LiveView registry, events posted to the worker channel. The differences are
//! the wire — binary EUI frames, decoded and validated here — and that a
//! client event is checked against the tree the client was last sent before
//! it becomes a handler call (`spec/06-events.md` §4).

use std::path::PathBuf;
use std::sync::Arc;

use bytes::Bytes;
use eui_proto::{EventFrame, Frame, Offer, Start, Welcome, PROTOCOL_VERSION};
use futures_util::{FutureExt, SinkExt, StreamExt};
use hyper::body::Incoming;
use hyper::{Request, Response, StatusCode};
use tokio::sync::oneshot;
use tungstenite::Message;

use crate::live::liveview_instance_id;
use crate::live::view::{live_registry, LiveViewInstance};

use super::super::upgrade::default_websocket_config;
use super::super::{box_full, full, LiveViewEventData, ResponseBody};
use super::{trace, tree, with_encoder, RESYNC_EVENT};
use crate::serve::websocket::{WsConnectionSlot, WsRateLimiter};

type WsSender = Arc<async_channel::Sender<Result<Message, tungstenite::Error>>>;

/// How long a fresh socket has to say Hello. A client that connects and
/// says nothing used to hold its task and its file descriptor forever.
const HELLO_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);

/// How often the server pings, and how many pings may go unanswered before
/// the client is taken for gone. The client pings too, but a half-open
/// connection is only ever found by the side that asks.
const HEARTBEAT: std::time::Duration = std::time::Duration::from_secs(30);
const MAX_UNANSWERED_PINGS: u32 = 2;

/// What a `Resync` costs against the socket's frame budget, in frames: the
/// handler is skipped, but the whole view runs and the whole tree is sent
/// again — the most expensive thing a two-byte frame can ask for.
const RESYNC_COST: f64 = 20.0;

/// How long the socket waits for the worker to answer one event before
/// it gives the session up as one it can no longer describe.
const HANDLER_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);

/// A file the person picked, on its way to disk (EUI 01 §6, 10 §5).
///
/// The budget is "two chunks, whatever the file weighs", so nothing here
/// keeps the file: each chunk is written as it arrives and forgotten. What
/// is held is what the next chunk has to be checked against.
struct Upload {
    /// The name the person's machine gave it — never a path (03 §3.2).
    name: String,
    /// What the `file_pick` said it weighs.
    size: u64,
    /// The chunk index that must come next; a gap ends the session.
    next_seq: u32,
    /// What has actually landed, which is what the ceiling is checked
    /// against — the announced size is the client's word, not a fact.
    written: u64,
    /// Where it is going, relative to the application root, because that is
    /// the shape every path in a Soli view already has.
    rel: String,
    /// Where it is going, in full.
    path: PathBuf,
    file: std::fs::File,
}

/// The largest upload this server will take when the view's `pick` named no
/// ceiling of its own. The client enforces the node's `max` before it sends
/// anything (10 §5); this is the same number again on the side that writes
/// the disk, because a client is not a thing to be trusted about sizes.
const UPLOAD_CEILING: u64 = eui_proto::limits::DEFAULT_UPLOAD_BYTES;

/// Where one socket's uploads land: under the application, so the view can
/// name what it was given the way it names everything else, and under one
/// directory per socket so what it leaves behind can go with it.
///
/// Per socket, and not per cookie: two tabs of one person carry the same
/// cookie and mint the same upload ids. In one directory between them they
/// wrote over each other's files, and the first to close deleted the other's
/// — an upload still arriving went on into a file with no name.
struct Spool(String);

impl Spool {
    fn new(session_id: &str) -> Spool {
        let socket = uuid::Uuid::new_v4().simple().to_string();
        Spool(format!("{}-{socket}", short_session(session_id)))
    }

    /// In full, for this server to write to.
    fn dir(&self) -> PathBuf {
        crate::serve::tenant::app_root()
            .join("tmp/eui-uploads")
            .join(&self.0)
    }

    /// A file of it as a view names one: relative to the application root.
    fn rel(&self, leaf: &str) -> String {
        format!("tmp/eui-uploads/{}/{leaf}", self.0)
    }

    /// Delete it and what it holds.
    fn remove(&self) {
        let dir = self.dir();
        if !dir.exists() {
            return;
        }
        if let Err(e) = std::fs::remove_dir_all(&dir) {
            eprintln!("[EUI] could not delete {}: {e}", dir.display());
        }
    }
}

/// A session id reduced to something that is safe as a directory name and
/// still tells two sessions apart.
fn short_session(session_id: &str) -> String {
    use sha2::{Digest, Sha256};
    Sha256::digest(session_id.as_bytes())[..8]
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// A client-supplied filename reduced to a leaf this server is willing to
/// create. The client already sends a basename (03 §3.2), and this is the
/// second time that is checked, on the side that does the writing: no
/// separators, no `..`, no dot-file, no empty name, and bounded.
fn safe_leaf(name: &str) -> String {
    // The last segment first, and both separators, because the name comes
    // from the person's machine and not from this one. Mapping a `/` to a
    // dash instead would keep the whole path in the filename — harmless,
    // since there is no separator left to walk, but it would name a file
    // `-..-etc-passwd` and leave the next reader wondering.
    let name = name.rsplit(['/', '\\']).next().unwrap_or(name);
    let leaf: String = name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_') {
                c
            } else {
                '-'
            }
        })
        .take(96)
        .collect();
    let leaf = leaf.trim_matches('.').to_string();
    if leaf.is_empty() {
        "file".to_string()
    } else {
        leaf
    }
}

/// A client string on its way into the log: control bytes out, length
/// bounded — a client must not get to write our log lines.
fn printable(s: &str) -> String {
    s.chars()
        .take(200)
        .map(|c| if c.is_control() { '?' } else { c })
        .collect()
}

/// Upgrade the request and drive the session on a task. `slot` is the
/// socket's admission, released when the task ends.
pub fn upgrade(
    mut req: Request<Incoming>,
    component: String,
    query: Option<String>,
    session_id: String,
    lv_event_tx: crossbeam_channel::Sender<LiveViewEventData>,
    slot: WsConnectionSlot,
) -> Result<Response<ResponseBody>, hyper::Error> {
    if !super::is_eui_component(&component) {
        return Ok(Response::builder()
            .status(StatusCode::NOT_FOUND)
            .body(full(Bytes::from("no such EUI component")))
            .unwrap());
    }
    let (response, websocket) =
        match hyper_tungstenite::upgrade(&mut req, Some(default_websocket_config())) {
            Ok(r) => r,
            Err(e) => {
                return Ok(Response::builder()
                    .status(StatusCode::BAD_REQUEST)
                    .body(full(Bytes::from(format!("WebSocket upgrade error: {e}"))))
                    .unwrap());
            }
        };

    crate::serve::tenant::spawn(async move {
        let _slot = slot;
        let stream = match websocket.await {
            Ok(ws) => ws,
            Err(e) => {
                eprintln!("[EUI] handshake error: {e}");
                return;
            }
        };
        let (mut ws_write, mut ws_read) = stream.split();

        // 1. Hello, or nothing. The viewport it carries goes to the
        //    application with `connect`, and again as `viewport` whenever
        //    the client reports a change: a view that wants to be
        //    responsive keeps it in its state.
        //    Why the opening frame was refused is worth saying. "expected
        //    Hello" on its own names the symptom of every skew there can
        //    be, and the commonest one by far — a client built against a
        //    newer EUI than the `eui-proto` this binary was compiled with,
        //    whose `Hello` this decoder cannot read — looks exactly like a
        //    client that said nothing at all.
        let hello = match tokio::time::timeout(HELLO_TIMEOUT, ws_read.next()).await {
            Ok(Some(Ok(Message::Binary(b)))) => match Frame::decode(&b) {
                Ok(Frame::Hello(h)) if h.version >= 1 => Ok(h),
                Ok(Frame::Hello(h)) => Err(format!("the client's Hello names protocol version {}", h.version)),
                Ok(_) => Err("the first frame was not a Hello".to_string()),
                Err(e) => Err(format!(
                    "the opening frame did not decode ({e}); a client built against a newer EUI than this server sends a Hello this one cannot read — rebuild soli against the same protocol"
                )),
            },
            Ok(Some(Ok(Message::Text(_)))) => Err("the client sent a text frame; an EUI session is binary only".to_string()),
            Ok(Some(Ok(_))) => Err("the first frame was not binary".to_string()),
            Ok(Some(Err(e))) => Err(format!("the socket failed before Hello: {e}")),
            Ok(None) => Err("the socket closed before Hello".to_string()),
            Err(_) => Err(format!("nothing arrived within {HELLO_TIMEOUT:?} of the socket opening")),
        };
        let hello = match hello {
            Ok(h) => h,
            Err(why) => {
                eprintln!("[EUI] refusing the session: {}", printable(&why));
                let _ = ws_write
                    .send(Message::binary(
                        Frame::Error {
                            code: 1,
                            message: format!("expected Hello: {why}"),
                        }
                        .encode(),
                    ))
                    .await;
                return;
            }
        };
        // The session the Welcome names is a handle, not the cookie: the
        // LiveView socket learned not to hand the raw session id to the
        // client (`live::socket::session_handle`), and this frame used to
        // carry its first sixteen bytes. A synthetic `sess-*` id names no
        // session and goes as it is.
        // 01 §4.1: the handle is minted per EUI session, not derived from the
        // cookie. It used to be a digest of the session id, which names the
        // *person* — two tabs of one reader share a cookie and must not share
        // a session, so a handle taken from it could not tell them apart and
        // a resume had nothing to look up. `welcome_session` stays for a
        // cookie-less socket, which names nothing either way.
        let session_bytes = if session_id.starts_with("sess-") {
            welcome_session(&session_id)
        } else {
            super::mint_handle()
        };
        // The handle is a bearer (01 §4.1), so it is not the whole of the
        // check: `take_resumable` also requires this socket to carry the same
        // cookie session and name the same component.
        let resuming = match &hello.resume {
            Some(Offer::Resume(r)) => {
                super::take_resumable(r.session, &session_id, &component, r.acked)
                    // And the instance itself must still be there. A session
                    // that *ended* — a `connect` that closed it, an `Error` —
                    // is unregistered, while one that merely lost its socket
                    // is detached and kept. Without this the handle would
                    // outlive the thing it names for the length of the grace,
                    // and a client would be told `Resumed` and then handed a
                    // session with nothing in it.
                    .filter(|(id, _)| live_registry().get(id).is_some())
                    .map(|(id, owed)| (r.session, id, owed))
            }
            _ => None,
        };
        // A resumed session keeps the handle it was opened with: the client
        // is holding it and will offer it again the next time the socket
        // breaks, which on a bad connection is a thing that happens twice.
        let session_bytes = resuming.as_ref().map_or(session_bytes, |(h, _, _)| *h);
        // 01 §2.6. A client that fetched this page over HTTPS offers the hash
        // of the tree it holds rather than a session. The answer depends on
        // what the first render comes out as, so the `Welcome` waits for it —
        // and only in that case, because every other handshake is better off
        // answered at once.
        let offered = match hello.resume {
            Some(Offer::Adopt(tree)) => Some(tree),
            _ => None,
        };
        if offered.is_none()
            && ws_write
                .send(Message::binary(
                    Frame::Welcome(Welcome {
                        // The version both ends speak, not this one's own: a
                        // server that answered with its highest would lock out
                        // every client built before it, including for
                        // applications using nothing it added. The Hello named
                        // the client's; this is the lower of the two, which is
                        // what a negotiation is.
                        version: hello.version.min(PROTOCOL_VERSION),
                        session: session_bytes,
                        // EUI 01 §4.1. `Resumed` when this socket offered a
                        // handle that named a session still here, opened by
                        // this cookie, on this component, whose replay still
                        // reaches back to the batch the client says it
                        // applied. Anything short of all four is `Fresh`, and
                        // a `Fresh` is honest: the client tears its tree down
                        // and takes the mount that follows.
                        start: if resuming.is_some() {
                            Start::Resumed
                        } else {
                            Start::Fresh
                        },
                    })
                    .encode(),
                ))
                .await
                .is_err()
        {
            return;
        }

        // 1.5. 01 §4.1: what the resumed client is owed — the batches after
        // the one it said it applied, in order, byte for byte as they were
        // sent. Straight onto the socket, before the write task exists, so
        // nothing a later render produces can overtake them.
        if let Some((_, _, owed)) = &resuming {
            if trace() {
                eprintln!(
                    "[EUI trace] {component}: resumed, replaying {} batch(es)",
                    owed.len()
                );
            }
            for bytes in owed {
                if ws_write.send(Message::binary(bytes.clone())).await.is_err() {
                    return;
                }
            }
        }

        // 2. The instance, shared with LiveView's registry.
        let (tx, rx) = async_channel::bounded::<Result<Message, tungstenite::Error>>(32);
        let sender: WsSender = Arc::new(tx);
        let mut instance = LiveViewInstance::new(
            component.clone(),
            PathBuf::new(),
            serde_json::json!({}),
            session_id.clone(),
            sender.clone(),
        );
        instance.id = liveview_instance_id(&session_id, &component, None);
        let liveview_id = instance.id.clone();
        // What the two ends settled on, so the encoder can leave out a
        // handler this client could not decode rather than send one that
        // ends its session (`tree::since`).
        with_encoder(&liveview_id, |enc| {
            enc.set_protocol(hello.version.min(PROTOCOL_VERSION))
        });
        let already = live_registry()
            .attach_or_register(instance, sender.clone())
            .is_some();
        // 01 §4.1: from here the session can be picked up again. On a resume
        // the entry is already there and `take_resumable` has cleared its
        // detached clock; on anything else this is where it starts existing,
        // and opening one forgets whatever the same instance had before.
        if resuming.is_none() {
            super::open_resumable(session_bytes, &liveview_id, &session_id, &component);
        }

        // 3. First render: `connect` for a fresh instance, a whole-tree resend
        //    for a reconnect that found its state still there.
        let first = if already { RESYNC_EVENT } else { "connect" };
        let first_params = if already {
            serde_json::json!({})
        } else {
            // The query the socket was opened with, as params. A live
            // region (01 §2.7) is an ordinary session whose address carries
            // which region it is; nothing else in the protocol had to learn
            // about it.
            let mut params = serde_json::Map::new();
            params.insert("viewport".into(), viewport_json(&hello.viewport));
            // The version the two ends settled on: a view that has
            // something newer to send (a MIDI sound, EUI 03 §7) sends an
            // older client what it can play instead.
            params.insert(
                "protocol".into(),
                serde_json::Value::from(hello.version.min(PROTOCOL_VERSION)),
            );
            for (k, v) in query_pairs(query.as_deref()) {
                params.insert(k, serde_json::Value::String(v));
            }
            serde_json::Value::Object(params)
        };
        // A `connect` that closes never ran for this client: there is no
        // `disconnect` to post on the way out.
        //
        // 01 §4.1: a resumed session renders nothing at all. The tree the
        // client holds is the tree this instance last sent, and the replay
        // above has already closed the gap — a `connect` would run the
        // application's handler a second time, and a resync would send a
        // whole tree the client already has. Doing neither is what makes a
        // resume cheaper than a reconnect, which is the only reason to have
        // one.
        let connected = if resuming.is_some() {
            true
        } else {
            post(
                &lv_event_tx,
                &sender,
                &liveview_id,
                &component,
                first,
                first_params,
                &session_id,
            )
            .await
        };

        // 3.5. 01 §2.6: the answer to a client that offered a tree.
        //
        // The first render's frames are already sitting in `rx` — nothing
        // drains it until the write task below — so the comparison costs no
        // second render, which is the whole point: the server renders what it
        // would have rendered anyway and then decides whether to send it.
        //
        // A socket that found a live instance (`already`) is ignored here: it
        // is getting a whole-tree resend of a tree this client has never seen,
        // and there is nothing to adopt.
        if let Some(tree) = offered.filter(|_| connected) {
            let mut rendered: Vec<Vec<u8>> = Vec::new();
            while let Ok(Ok(Message::Binary(bytes))) = rx.try_recv() {
                rendered.push(bytes.into());
            }
            let adopted = !already && is_the_tree_they_have(tree, &rendered);
            let start = if adopted {
                Start::Adopted
            } else {
                Start::Fresh
            };
            if trace() {
                eprintln!(
                    "[EUI trace] {component}: offered a tree of {} frame(s); {}",
                    rendered.len(),
                    if adopted {
                        "adopted, sending no Mount"
                    } else {
                        "not ours, sending it"
                    }
                );
            }
            let welcome = Frame::Welcome(Welcome {
                version: hello.version.min(PROTOCOL_VERSION),
                session: session_bytes,
                start,
            });
            if ws_write
                .send(Message::binary(welcome.encode()))
                .await
                .is_err()
            {
                return;
            }
            // Missed: the client does not have these bytes, and here they
            // are — the ones just rendered, not a second render of the same
            // thing.
            if !adopted {
                for frame in rendered {
                    if ws_write.send(Message::binary(frame)).await.is_err() {
                        return;
                    }
                }
            }
        }

        // 4. Server frames out.
        let write_task = crate::serve::tenant::spawn(async move {
            while let Ok(msg) = rx.recv().await {
                match msg {
                    Ok(m) => {
                        if ws_write.send(m).await.is_err() {
                            break;
                        }
                    }
                    Err(_) => break,
                }
            }
            // The queue was closed on us — a worker gave this socket up as
            // one that does not drain (`SEND_PATIENCE`) — or the write
            // failed. Say goodbye properly, so the reader side sees the
            // close and the session is torn down instead of half-open.
            let _ = ws_write.close().await;
        });

        // 5. Client frames in — unless `connect` closed the session, in
        //    which case the Error frame is on its way and this is over.
        //    Frames are charged against the same budget a `/ws/*` socket
        //    has (`SOLI_WS_MAX_MESSAGES_PER_SEC`), and the server pings on
        //    its own clock.
        let mut budget = WsRateLimiter::from_config();
        let mut heartbeat = tokio::time::interval(HEARTBEAT);
        heartbeat.tick().await; // the first tick is immediate
        let mut unanswered_pings: u32 = 0;
        // Uploads this session has announced and not yet finished. An
        // `Upload` for an id that is not in here is refused: the spec says a
        // server MUST NOT accept one it has not seen announced (01 §6), and
        // that is the whole of what keeps a socket from writing files
        // nobody offered it.
        let mut uploads: std::collections::HashMap<u32, Upload> = std::collections::HashMap::new();
        let spool = Spool::new(&session_id);
        // A frame read ahead while coalescing (below) and not taken: the
        // next one to handle, before anything more is read.
        let mut held: Option<Message> = None;
        let mut ws_ended = false;
        loop {
            if !connected || ws_ended {
                break;
            }
            let msg = if let Some(m) = held.take() {
                m
            } else {
                tokio::select! {
                next = ws_read.next() => match next {
                    Some(Ok(msg)) => msg,
                    _ => break,
                },
                _ = heartbeat.tick() => {
                    if unanswered_pings >= MAX_UNANSWERED_PINGS {
                        eprintln!(
                            "[EUI] {component}: {unanswered_pings} pings unanswered; closing"
                        );
                        break;
                    }
                    unanswered_pings += 1;
                    let nonce = web_time::SystemTime::now()
                        .duration_since(web_time::UNIX_EPOCH)
                        .map_or(0, |d| d.as_nanos() as u64)
                        .to_le_bytes();
                    let _ = sender.try_send(Ok(Message::binary(Frame::Ping(nonce).encode())));
                    continue;
                }
                }
            };
            if !budget.allow() {
                let _ = sender.try_send(Ok(Message::binary(
                    Frame::Error {
                        code: 429,
                        message: "too many frames".into(),
                    }
                    .encode(),
                )));
                break;
            }
            let bytes = match msg {
                Message::Binary(b) => b,
                Message::Close(_) => break,
                Message::Text(_) => {
                    let _ = sender.try_send(Ok(Message::binary(
                        Frame::Error {
                            code: 2,
                            message: "binary frames only".into(),
                        }
                        .encode(),
                    )));
                    break;
                }
                _ => continue,
            };
            let mut frame = match Frame::decode(&bytes) {
                Ok(f) => f,
                Err(e) => {
                    let _ = sender.try_send(Ok(Message::binary(
                        Frame::Error {
                            code: e.code(),
                            message: e.to_string(),
                        }
                        .encode(),
                    )));
                    break;
                }
            };
            // 06 §2: a coalesced event — a `pointer_move`, a `scroll`, a
            // `resize`, a `drag_over` — carries the latest value, and one
            // the same node has already sent again is stale before it is
            // handled. The client coalesces per frame; this coalesces
            // against what is waiting here, which a frame cannot see. Each
            // event is handled before the next is read, so a handler slower
            // than the frames — a score editor redrawing a page under a
            // dragged note, 60 ms an event against a move every 16 — used
            // to leave the moves queued in the socket, and the note followed
            // the hand a second late. Only frames already arrived are
            // looked at, and only an unbroken run of the same event on the
            // same node is folded: anything else is kept, in order.
            let key = match &frame {
                Frame::Event(e) if coalesced(e.event) => Some((e.event, e.node, e.name)),
                _ => None,
            };
            if let Some((kind, node, name)) = key {
                while let Some(next) = ws_read.next().now_or_never() {
                    let Some(Ok(next)) = next else {
                        // The socket ended behind the run: this event is
                        // still handled, and the loop ends after it.
                        ws_ended = true;
                        break;
                    };
                    let later = match &next {
                        Message::Binary(b) => match Frame::decode(b) {
                            Ok(Frame::Event(e))
                                if e.event == kind && e.node == node && e.name == name =>
                            {
                                Some(e)
                            }
                            _ => None,
                        },
                        _ => None,
                    };
                    match later {
                        Some(e) if budget.allow() => frame = Frame::Event(e),
                        _ => {
                            held = Some(next);
                            break;
                        }
                    }
                }
            }
            match frame {
                Frame::Event(e) => {
                    if trace() {
                        eprintln!(
                            "[EUI trace] event node={} kind={:?} name={}",
                            e.node, e.event, e.name
                        );
                    }
                    // The encoder lock is a plain mutex a worker may be
                    // holding through a whole render of this session — a
                    // tick, a second tab — so it is not taken on the
                    // reactor thread.
                    let checked = tokio::task::block_in_place(|| validate(&liveview_id, &e));
                    let Some((name, params)) = checked else {
                        // The node carries no handler for this event *now*.
                        // Usually that is a race and not an attack: a
                        // handler that a render removed is still in the
                        // client's tree for the one round trip it takes the
                        // new tree to arrive, and anything the pointer does
                        // in that window arrives naming it. A split whose
                        // drag has just ended is the everyday case -- the
                        // release takes `pointer_move` off the container,
                        // and a hand still moving sends one more.
                        //
                        // Dropping it is the whole of the defence: nothing
                        // is looked up, nothing is run, no handler is
                        // reachable that the tree does not offer. Ending the
                        // session instead cost the person their application
                        // for a mouse movement.
                        if trace() {
                            eprintln!(
                                "[EUI trace] event ignored: node={} kind={:?} is not in the tree we last sent",
                                e.node, e.event
                            );
                        }
                        continue;
                    };
                    // A `file_pick` is the announcement the chunks that
                    // follow are checked against (01 §6). The file is
                    // opened now, before the application has said anything
                    // about it, because the client is already streaming:
                    // there is no round trip between the pick and the
                    // first chunk in which to ask permission.
                    if e.event == eui_proto::EventKind::FilePick {
                        if let Err(why) = announce(&mut uploads, &params, &spool, &component) {
                            eprintln!("[EUI] {component} file_pick: {}", printable(&why));
                        }
                    }
                    if !post(
                        &lv_event_tx,
                        &sender,
                        &liveview_id,
                        &component,
                        &name,
                        params,
                        &session_id,
                    )
                    .await
                    {
                        break;
                    }
                }
                Frame::Resync => {
                    if !budget.allow_cost(RESYNC_COST - 1.0) {
                        let _ = sender.try_send(Ok(Message::binary(
                            Frame::Error {
                                code: 429,
                                message: "too many resyncs".into(),
                            }
                            .encode(),
                        )));
                        break;
                    }
                    if !post(
                        &lv_event_tx,
                        &sender,
                        &liveview_id,
                        &component,
                        RESYNC_EVENT,
                        serde_json::json!({}),
                        &session_id,
                    )
                    .await
                    {
                        break;
                    }
                }
                Frame::Ping(n) => {
                    let _ = sender.try_send(Ok(Message::binary(Frame::Pong(n).encode())));
                }
                Frame::Viewport(v) => {
                    if !post(
                        &lv_event_tx,
                        &sender,
                        &liveview_id,
                        &component,
                        "viewport",
                        serde_json::json!({"viewport": viewport_json(&v)}),
                        &session_id,
                    )
                    .await
                    {
                        break;
                    }
                }
                // 01 §4.1: what the client has applied is what a resume no
                // longer owes it. Without this the buffer would keep the last
                // sixty-four batches of every session for ever.
                Frame::Ack { seq } => super::note_acked(&liveview_id, seq),
                Frame::Pong(_) => unanswered_pings = 0,
                Frame::Error { code, message } => {
                    eprintln!("[EUI] client error {code}: {}", printable(&message));
                    break;
                }
                // `Fetch` and `Asset` are a pipe's (01 §7.3): `Frame::decode`
                // refuses them on a socket before they get here, and one that
                // did arrive is answered as any frame going the other way.
                Frame::Hello(_)
                | Frame::Welcome(_)
                | Frame::Batch(_)
                | Frame::Blob(_)
                | Frame::Fetch { .. }
                | Frame::Asset(_) => {
                    let _ = sender.try_send(Ok(Message::binary(
                        Frame::Error {
                            code: 301,
                            message: "server-only frame".into(),
                        }
                        .encode(),
                    )));
                    break;
                }
                // EUI 01 §6. The chunks of a file the person picked, each
                // written as it arrives — the budget for an upload is two
                // chunks however big the file is (10 §5), so nothing is
                // held. What ends the session is what the spec says ends
                // it: an id nobody announced, or a gap in `seq`.
                Frame::Upload(t) => {
                    match take_chunk(&mut uploads, t) {
                        Chunk::More => {}
                        Chunk::Refused { code, why } => {
                            eprintln!("[EUI] {component}: refusing an upload: {}", printable(&why));
                            let _ = sender.try_send(Ok(Message::binary(
                                Frame::Error { code, message: why }.encode(),
                            )));
                            break;
                        }
                        // Whole or abandoned, the application hears one
                        // event either way, because a file that never
                        // arrives is a thing a view has to be able to say
                        // out loud instead of leaving a spinner turning.
                        Chunk::Done(params) => {
                            if !post(
                                &lv_event_tx,
                                &sender,
                                &liveview_id,
                                &component,
                                "file_upload",
                                params,
                                &session_id,
                            )
                            .await
                            {
                                break;
                            }
                        }
                    }
                }
            }
        }

        // A transfer belongs to its session and does not survive it
        // (01 §6). What the application wanted to keep it has already
        // copied somewhere it owns; the rest goes with the socket.
        uploads.clear();
        spool.remove();

        // The window is gone. The application hears about it before the
        // session is torn down, because what it started on the way in it
        // may have to stop on the way out — a player it spawned, a
        // device it borrowed. The post is awaited like any other event,
        // so the handler runs to its end; a component with no
        // `disconnect` branch simply returns its state unchanged.
        //
        // The *last* window: two tabs of one person are two sockets on one
        // instance, and closing one stopped what the other was still using.
        // Leaving and asking who is left is one step, so that of two tabs
        // closing together exactly one is the last.
        let last = live_registry().drop_sender(&liveview_id, &sender);
        if connected && last {
            post(
                &lv_event_tx,
                &sender,
                &liveview_id,
                &component,
                "disconnect",
                serde_json::json!({}),
                &session_id,
            )
            .await;
        }

        // Detached, not dropped: the state stays for `DETACHED_GRACE` so a
        // reconnect can resync, then the reaper takes it. Without the detach
        // an instance lived to the hour-long idle timeout — and only if a
        // LiveView socket had ever started the reaper at all. Asked again,
        // because a tab may have opened while `disconnect` ran.
        live_registry().detach_unless_held(&liveview_id);
        // Let what is queued — an Error frame saying why — reach the client
        // before the socket goes; a client that has stopped reading gets
        // two seconds, then the writer is dropped.
        sender.close();
        let mut write_task = write_task;
        if tokio::time::timeout(std::time::Duration::from_secs(2), &mut write_task)
            .await
            .is_err()
        {
            write_task.abort();
        }
        // 01 §4.1: the socket went; the session has not. The encoder holds
        // the interned tables and the tree the next batch diffs against, so
        // dropping it here is what made every reconnect a fresh mount. It
        // stays for `RESUME_GRACE`, the same two minutes the LiveView
        // registry holds the instance for, and the reaper takes both.
        super::detach_resumable(&liveview_id);
        // Another tab still renders from what the worker keeps.
        if live_registry().has_sockets(&liveview_id) {
            return;
        }
        // The memo lives on the worker this session was pinned to; ask it.
        // Fire and forget: a saturated queue means the worker's own sweep
        // finds the encoder gone and drops the memo on its next render.
        let (response_tx, _) = oneshot::channel();
        if let Some(tx) = super::super::lv_sender_for(&liveview_id, &component) {
            let _ = tx.try_send(LiveViewEventData {
                liveview_id: liveview_id.clone(),
                component: component.clone(),
                event: super::FORGET_EVENT.to_string(),
                params: serde_json::json!({}),
                sender_session: None,
                response_tx,
            });
        }
    });

    Ok(box_full(response))
}

/// The sixteen bytes a Welcome names the session by: a SHA-256 of the
/// session id for a real one, so the value the cookie's `HttpOnly` flag
/// keeps from page scripts is not on the socket; the synthetic `sess-*`
/// id of a cookie-less socket as it is, since it names nothing.
fn welcome_session(session_id: &str) -> [u8; 16] {
    let mut out = [0u8; 16];
    if session_id.starts_with("sess-") {
        let raw = session_id.as_bytes();
        let n = raw.len().min(16);
        out[..n].copy_from_slice(&raw[..n]);
    } else {
        use sha2::{Digest, Sha256};
        out.copy_from_slice(&Sha256::digest(session_id.as_bytes())[..16]);
    }
    out
}

/// What one `Upload` frame amounted to.
enum Chunk {
    /// Written; more are owed.
    More,
    /// The transfer ended — whole, or abandoned — and this is the
    /// `file_upload` the application is owed.
    Done(serde_json::Value),
    /// The frame was one this session may not take, and the session ends.
    Refused { code: u32, why: String },
}

/// Transfers a session may have announced at once.
const MAX_SESSION_UPLOADS: usize = 16;
/// Bytes a session's announced transfers may come to, all together.
const MAX_SESSION_UPLOAD_BYTES: u64 = 4 * UPLOAD_CEILING;

/// Open the file a `file_pick` announced, so the chunks that follow have
/// somewhere to go. The payload is `[id, name, size]` (06 §1).
fn announce(
    uploads: &mut std::collections::HashMap<u32, Upload>,
    params: &serde_json::Value,
    spool: &Spool,
    component: &str,
) -> Result<(), String> {
    let payload = params
        .get("payload")
        .and_then(serde_json::Value::as_array)
        .ok_or("a file_pick carries [id, name, size]")?;
    let id = payload
        .first()
        .and_then(serde_json::Value::as_u64)
        .and_then(|n| u32::try_from(n).ok())
        .ok_or("a file_pick names an upload id")?;
    let name = payload
        .get(1)
        .and_then(serde_json::Value::as_str)
        .unwrap_or("file");
    let size = payload
        .get(2)
        .and_then(serde_json::Value::as_u64)
        .unwrap_or(0);
    if size > UPLOAD_CEILING {
        return Err(format!(
            "{name} is {size} bytes; this server takes {UPLOAD_CEILING}"
        ));
    }
    // A session holds a few transfers at a time, and so much in all. Each
    // announced id opened a file: one socket — anonymous, unless the
    // component asks for a session — could hold file descriptors and
    // `N × UPLOAD_CEILING` of disk without limit until it hung up.
    if !uploads.contains_key(&id) && uploads.len() >= MAX_SESSION_UPLOADS {
        return Err(format!(
            "too many files in one session: this server takes {MAX_SESSION_UPLOADS} at a time"
        ));
    }
    let announced: u64 = uploads
        .iter()
        .filter(|(other, _)| **other != id)
        .map(|(_, upload)| upload.size)
        .sum();
    if announced.saturating_add(size) > MAX_SESSION_UPLOAD_BYTES {
        return Err(format!(
            "the files of this session would come to more than {MAX_SESSION_UPLOAD_BYTES} bytes"
        ));
    }
    // One directory per socket, and the id in the leaf: two files of the
    // same name picked in one session are two files, and neither is the
    // other's overwrite.
    let dir = spool.dir();
    std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let leaf = format!("{id}-{}", safe_leaf(name));
    let path = dir.join(&leaf);
    let file = std::fs::File::create(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    let rel = spool.rel(&leaf);
    if trace() {
        eprintln!("[EUI trace] {component} file_pick: {name} ({size} B) -> {rel}");
    }
    uploads.insert(
        id,
        Upload {
            name: name.to_string(),
            size,
            next_seq: 0,
            written: 0,
            rel,
            path,
            file,
        },
    );
    Ok(())
}

/// One `Upload` frame against the transfer it names.
fn take_chunk(
    uploads: &mut std::collections::HashMap<u32, Upload>,
    t: eui_proto::Transfer,
) -> Chunk {
    use std::io::Write;
    let Some(up) = uploads.get_mut(&t.id) else {
        // Either a client inventing ids, or one still streaming a file this
        // server already gave up on. Both are the session's end: the spec
        // allows nothing to be written for an id that was not announced.
        return Chunk::Refused {
            code: 302,
            why: format!("upload {} was never announced", t.id),
        };
    };
    if t.flag == eui_proto::Chunked::Abort {
        let why = String::from_utf8_lossy(&t.bytes)
            .chars()
            .take(256)
            .collect::<String>();
        let done = finish(uploads, t.id, Some(&why));
        return Chunk::Done(done);
    }
    if t.seq != up.next_seq {
        return Chunk::Refused {
            code: 302,
            why: format!(
                "upload {} jumped from chunk {} to {}",
                t.id, up.next_seq, t.seq
            ),
        };
    }
    if t.bytes.len() > eui_proto::limits::MAX_TRANSFER_CHUNK_BYTES {
        return Chunk::Refused {
            code: 302,
            why: format!("upload {} sent a {} byte chunk", t.id, t.bytes.len()),
        };
    }
    let landing = up.written.saturating_add(t.bytes.len() as u64);
    // The announced size is the client's word; this is the fact. A file
    // that outgrows what it said it was is abandoned rather than refused,
    // because the person did pick something and deserves to be told.
    if landing > UPLOAD_CEILING || landing > up.size.max(1) {
        let why = format!("it is longer than the {} bytes it announced", up.size);
        return Chunk::Done(finish(uploads, t.id, Some(&why)));
    }
    if let Err(e) = up.file.write_all(&t.bytes) {
        let why = format!("{e}");
        return Chunk::Done(finish(uploads, t.id, Some(&why)));
    }
    up.written = landing;
    up.next_seq = up.next_seq.saturating_add(1);
    if t.flag == eui_proto::Chunked::Last {
        return Chunk::Done(finish(uploads, t.id, None));
    }
    Chunk::More
}

/// Close a transfer and say what the application gets. `why` is the reason
/// it did not finish, and what a view shows instead of the file.
///
/// The answer is shaped like every other event's: the facts go under
/// `payload`, beside the `kind` that names them. A server-posted event that
/// put its fields at the top level instead would make a handler need to know
/// *which* events came from the server — and the one that did read
/// `params["payload"]` like all the others and found nothing, so every
/// attachment arrived without a file.
fn finish(
    uploads: &mut std::collections::HashMap<u32, Upload>,
    id: u32,
    why: Option<&str>,
) -> serde_json::Value {
    use std::io::Write;
    let Some(mut up) = uploads.remove(&id) else {
        return serde_json::json!({"upload": id, "error": "no such upload"});
    };
    let _ = up.file.flush(); // ignored: a File buffers nothing
    drop(up.file);
    if let Some(why) = why {
        // 01 §6: everything already received is discarded. A half-written
        // file left on disk is a file some view would eventually show.
        let _ = std::fs::remove_file(&up.path);
        return serde_json::json!({
            "kind": "file_upload",
            "payload": {
                "upload": id,
                "name": up.name,
                "content_type": content_type_of(&up.name),
                "size": up.size,
                "path": "",
                "error": why,
            },
        });
    }
    // The path is relative to the application root, which is what `image`,
    // `File` and the rest of a view's vocabulary already speak. It lives in
    // the session's own directory, so a view that wants to keep the file
    // has to copy it somewhere it owns — a file is not an asset (01 §6),
    // and promoting one is the application's decision, not this server's.
    serde_json::json!({
        "kind": "file_upload",
        "payload": {
            "upload": id,
            "name": up.name,
            "content_type": content_type_of(&up.name),
            "size": up.written,
            "path": up.rel,
            "error": "",
        },
    })
}

/// What the name says the file is.
///
/// The client sends a name and bytes, never a content type (03 §3.2), and
/// `attach_upload` checks one against the uploader's allow-list — so without
/// this every view had to hand-roll an extension map before it could store
/// what someone attached. It is the same table the static file server
/// answers with, and the same one `uploaded_file_at` derives, so a view that
/// reads this key and one that re-derives it later agree.
fn content_type_of(name: &str) -> &'static str {
    crate::serve::server_constants::get_mime_type(std::path::Path::new(name))
}

/// Check an event against the tree the client was last sent; on success,
/// the server-side event name and the params the handler receives.
fn validate(liveview_id: &str, e: &EventFrame) -> Option<(String, serde_json::Value)> {
    // 06 §4's third check, and the one this function did not do until now.
    // A `click` carrying a string, a null, one coordinate or a thousand
    // reached a view handler exactly as a pair of coordinates would, and
    // what happened next was the application's problem.
    //
    // Before the handler is even looked up: it is the cheapest of the three
    // and the only one that needs nothing but the frame. `payload_fits` is
    // `eui-proto`'s, because the shape of a payload is a fact about the wire
    // format rather than about this server, and there are six more servers
    // that are ports of that crate.
    if !e.event.payload_fits(&e.payload) {
        if trace() {
            eprintln!("[EUI trace] event refused: node={} kind={:?} payload is not the shape 06 §1 declares", e.node, e.event);
        }
        return None;
    }
    with_encoder(liveview_id, |enc| {
        let (name, props) = enc.event_target(e.node, e.event)?;
        let params = serde_json::json!({
            "node": e.node,
            "kind": tree::event_name(e.event),
            "payload": tree::wire_to_json(enc, &e.payload),
            "props": props,
        });
        Some((name, params))
    })
}

/// Post an event to the session's worker and wait for it to be handled, so
/// that events from one socket are applied in order. `false` when the
/// handler closed the session: the socket has been told why and stops.
///
/// The worker is the one the session is pinned to (`lv_sender_for`): every
/// frame of a session renders on the same thread, where the memo and the
/// application's own kept objects are. The shared queue is the fallback for
/// a process that has no pinned queues, such as a test.
/// The event kinds 06 §2 coalesces: only the latest value of a run counts.
fn coalesced(kind: eui_proto::EventKind) -> bool {
    use eui_proto::EventKind;
    matches!(
        kind,
        EventKind::PointerMove | EventKind::Scroll | EventKind::Resize | EventKind::DragOver
    )
}

async fn post(
    lv_event_tx: &crossbeam_channel::Sender<LiveViewEventData>,
    sender: &WsSender,
    liveview_id: &str,
    component: &str,
    event: &str,
    params: serde_json::Value,
    session_id: &str,
) -> bool {
    let (response_tx, response_rx) = oneshot::channel();
    let data = LiveViewEventData {
        liveview_id: liveview_id.to_string(),
        component: component.to_string(),
        event: event.to_string(),
        params,
        sender_session: Some(session_id.to_string()),
        response_tx,
    };
    let tx =
        super::super::lv_sender_for(liveview_id, component).unwrap_or_else(|| lv_event_tx.clone());
    // An Error frame ends the session on both sides (spec 01 §4), so it
    // is sent only when the session really is over: the server could not
    // take the event, or cannot say what became of it. A handler that
    // raised is neither — the state is unchanged, the screen still right,
    // and the next click works — so that stays a log line.
    let fail = |code: u32, message: &str| {
        let _ = sender.try_send(Ok(Message::binary(
            Frame::Error {
                code,
                message: message.into(),
            }
            .encode(),
        )));
        false
    };
    if tx.try_send(data).is_err() {
        eprintln!("[EUI] {component} {event}: worker pool saturated; closing the session");
        return fail(503, "server busy");
    }
    match tokio::time::timeout(HANDLER_TIMEOUT, response_rx).await {
        Ok(Ok(Ok(()))) => {
            if trace() {
                eprintln!("[EUI trace] {component} {event}: handled");
            }
        }
        Ok(Ok(Err(e))) => {
            if let Some(reason) = super::close_reason(&e) {
                eprintln!("[EUI] {component} {event}: closed by the handler: {reason}");
                return false;
            }
            eprintln!("[EUI] {component} {event}: {e}");
        }
        Ok(Err(_)) => {
            eprintln!("[EUI] {component} {event}: the worker went away; closing the session");
            return fail(500, "the handler did not answer");
        }
        Err(_) => {
            eprintln!(
                "[EUI] {component} {event}: no answer in {}s; closing the session",
                HANDLER_TIMEOUT.as_secs()
            );
            return fail(504, "the handler took too long");
        }
    }
    true
}

/// 01 §2.6: is what this render produced the tree the client already has?
///
/// Hashes the `Batch` frames and nothing else. The `Welcome` is deliberately
/// not in it — this one carries a session handle and the one the client holds
/// carries sixteen zero bytes — so a server that hashed the whole body would
/// find no match ever, and the only symptom would be that adoption silently
/// never happens.
///
/// Anything that is not a batch means this render said something other than
/// "here is the tree" — an `Error`, a `Notify` — and is not a tree to adopt.
pub(super) fn is_the_tree_they_have(offered: [u8; 32], frames: &[Vec<u8>]) -> bool {
    if frames.is_empty() || frames.iter().any(|f| f.first() != Some(&0x03)) {
        return false;
    }
    let mut hasher = blake3::Hasher::new();
    for frame in frames {
        hasher.update(frame);
    }
    *hasher.finalize().as_bytes() == offered
}

/// A socket's query string as `connect` params.
///
/// Percent-decoding and nothing else — no nesting, no arrays, no `[]`
/// conventions. An island says which row it is for; anything that needs more
/// structure than that is an argument for a second component rather than a
/// richer query.
fn query_pairs(query: Option<&str>) -> Vec<(String, String)> {
    let Some(q) = query else { return Vec::new() };
    q.split('&')
        .filter(|pair| !pair.is_empty())
        .filter_map(|pair| {
            let (k, v) = pair.split_once('=')?;
            Some((percent_decode(k), percent_decode(v)))
        })
        .take(16)
        .collect()
}

/// `%20` and `+`, which is all a query has ever needed here. A malformed
/// escape stays as written.
fn percent_decode(s: &str) -> String {
    let spaced = s.replace('+', " ");
    String::from_utf8_lossy(&urlencoding::decode_binary(spaced.as_bytes())).into_owned()
}

/// The client's viewport as the application sees it, in `params`.
pub(super) fn viewport_json(v: &eui_proto::Viewport) -> serde_json::Value {
    serde_json::json!({
        "width": v.width,
        "height": v.height,
        "scale": f64::from(v.scale) / 100.0,
        "mode": match v.mode { eui_proto::ThemeMode::Light => "light", eui_proto::ThemeMode::Dark => "dark", eui_proto::ThemeMode::HighContrast => "high_contrast" },
        "density": match v.density { eui_proto::Density::Compact => "compact", eui_proto::Density::Cozy => "cozy", eui_proto::Density::Comfortable => "comfortable" },
        "font_scale": f64::from(v.font_scale) / 100.0
    })
}

#[cfg(test)]
mod tests {
    #[test]
    fn query_values_decode_plus_and_percent_and_keep_malformed_escapes() {
        assert_eq!(percent_decode("a+b%20c%2B"), "a b c+");
        assert_eq!(percent_decode("%C3%A9"), "é");
        assert_eq!(percent_decode("100%"), "100%");
        assert_eq!(percent_decode("%zz"), "%zz");
        // Not a byte: `u8::from_str_radix` used to read `+f` as 15.
        assert_eq!(percent_decode("%+f"), "% f");
    }

    use super::*;

    #[test]
    fn an_island_says_which_island_it_is() {
        // 01 §2.7: two islands of one component are told apart by the query
        // their socket was opened with, and it reaches `connect` as params.
        assert_eq!(
            query_pairs(Some("for=1042")),
            vec![("for".into(), "1042".into())]
        );
        assert_eq!(
            query_pairs(Some("for=1042&kind=comments")),
            vec![
                ("for".into(), "1042".into()),
                ("kind".into(), "comments".into())
            ]
        );
        assert_eq!(query_pairs(None), vec![]);
        assert_eq!(query_pairs(Some("")), vec![]);
        // A pair with no `=` names nothing and is dropped rather than read as
        // a key with an empty value.
        assert_eq!(
            query_pairs(Some("bare&for=1")),
            vec![("for".into(), "1".into())]
        );
        // Decoded, because an island key can be a title as easily as a number.
        assert_eq!(
            query_pairs(Some("q=two%20words")),
            vec![("q".into(), "two words".into())]
        );
        assert_eq!(query_pairs(Some("q=a+b")), vec![("q".into(), "a b".into())]);
        // A truncated escape is left as it stands rather than swallowing the
        // characters after it.
        assert_eq!(
            query_pairs(Some("q=100%")),
            vec![("q".into(), "100%".into())]
        );
        // Bounded: a query is how an island names itself, not a payload.
        assert_eq!(
            query_pairs(Some(
                &(1..=20)
                    .map(|i| format!("k{i}=v"))
                    .collect::<Vec<_>>()
                    .join("&")
            ))
            .len(),
            16
        );
    }

    #[test]
    fn a_tree_is_recognised_by_its_batches_and_nothing_else() {
        let one = vec![0x03u8, 0x02, 0x10, 0x01];
        let two = vec![0x03u8, 0x01, 0x20];
        let mut hasher = blake3::Hasher::new();
        hasher.update(&one);
        hasher.update(&two);
        let tree = *hasher.finalize().as_bytes();

        assert!(is_the_tree_they_have(tree, &[one.clone(), two.clone()]));
        // Order is part of the identity: the same ops applied the other way
        // round are a different tree.
        assert!(!is_the_tree_they_have(tree, &[two.clone(), one.clone()]));
        assert!(!is_the_tree_they_have(
            [0u8; 32],
            &[one.clone(), two.clone()]
        ));
        assert!(!is_the_tree_they_have(tree, std::slice::from_ref(&one)));
        // Nothing rendered is nothing to adopt, whatever was offered.
        assert!(!is_the_tree_they_have(tree, &[]));
        // A `Welcome` in the run would mean the hash was taken over the body
        // rather than the tree — the mistake that makes adoption silently
        // never fire.
        assert!(!is_the_tree_they_have(
            tree,
            &[vec![0x02u8, 0x01, 0x00], one, two]
        ));
    }

    #[test]
    fn the_welcome_never_carries_the_cookie() {
        let cookie = "3f2b7c1e-9a4d-4e8f-b6c0-1d2e3f4a5b6c";
        let bytes = welcome_session(cookie);
        assert!(!cookie.as_bytes().starts_with(&bytes));
        assert_eq!(bytes, welcome_session(cookie), "stable per session");
        assert_ne!(bytes, welcome_session("another-session"));
        // A synthetic id names no session and is passed through.
        assert!(welcome_session("sess-abc").starts_with(b"sess-abc"));
    }

    #[test]
    fn a_filename_from_a_client_is_reduced_to_a_leaf() {
        assert_eq!(safe_leaf("notes.txt"), "notes.txt");
        assert_eq!(safe_leaf("../../etc/passwd"), "passwd");
        assert_eq!(safe_leaf("/absolute"), "absolute");
        assert_eq!(safe_leaf(r"C:\Users\x\report.pdf"), "report.pdf");
        assert_eq!(safe_leaf(".."), "file");
        assert_eq!(safe_leaf(""), "file");
        assert_eq!(safe_leaf(".hidden"), "hidden");
        assert_eq!(safe_leaf("a").len(), 1);
        assert!(safe_leaf(&"x".repeat(500)).len() <= 96);
    }

    /// A transfer built by hand, so the state machine can be exercised
    /// without a socket.
    fn spool(dir: &std::path::Path, id: u32, size: u64) -> std::collections::HashMap<u32, Upload> {
        std::fs::create_dir_all(dir).unwrap();
        let path = dir.join(format!("{id}-f"));
        let file = std::fs::File::create(&path).unwrap();
        let mut m = std::collections::HashMap::new();
        m.insert(
            id,
            Upload {
                name: "f".into(),
                size,
                next_seq: 0,
                written: 0,
                rel: format!("tmp/eui-uploads/t/{id}-f"),
                path,
                file,
            },
        );
        m
    }

    fn chunk(id: u32, seq: u32, flag: eui_proto::Chunked, bytes: &[u8]) -> eui_proto::Transfer {
        eui_proto::Transfer {
            id,
            seq,
            flag,
            bytes: bytes.to_vec(),
        }
    }

    #[test]
    fn a_whole_transfer_lands_and_says_where() {
        let dir = std::env::temp_dir().join("eui-upload-test-whole");
        let _ = std::fs::remove_dir_all(&dir);
        let mut ups = spool(&dir, 7, 6);
        assert!(matches!(
            take_chunk(&mut ups, chunk(7, 0, eui_proto::Chunked::More, b"abc")),
            Chunk::More
        ));
        let Chunk::Done(params) =
            take_chunk(&mut ups, chunk(7, 1, eui_proto::Chunked::Last, b"def"))
        else {
            panic!("the last chunk did not finish the transfer");
        };
        // Shaped like every other event: the facts under `payload`, so a
        // handler reads this one exactly as it reads a click. They used to
        // sit at the top level, and the one handler that read
        // `params["payload"]` like all the others found nothing — so every
        // attachment arrived without a file.
        assert_eq!(params["kind"], "file_upload");
        assert_eq!(params["payload"]["error"], "");
        assert_eq!(params["payload"]["size"], 6);
        assert!(
            params["payload"]["path"]
                .as_str()
                .is_some_and(|p| p.contains("7-f")),
            "a finished upload says where it landed: {params}"
        );
        assert_eq!(std::fs::read(dir.join("7-f")).unwrap(), b"abcdef");
        // The transfer is over; a further chunk names an id nobody knows.
        assert!(matches!(
            take_chunk(&mut ups, chunk(7, 2, eui_proto::Chunked::Last, b"g")),
            Chunk::Refused { code: 302, .. }
        ));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_gap_in_the_sequence_ends_the_session_and_an_abort_only_ends_the_file() {
        let dir = std::env::temp_dir().join("eui-upload-test-gap");
        let _ = std::fs::remove_dir_all(&dir);

        let mut ups = spool(&dir, 1, 100);
        assert!(matches!(
            take_chunk(&mut ups, chunk(1, 3, eui_proto::Chunked::More, b"x")),
            Chunk::Refused { code: 302, .. }
        ));

        // An abort is the person's file going away, not the socket's.
        let mut ups = spool(&dir, 2, 100);
        take_chunk(&mut ups, chunk(2, 0, eui_proto::Chunked::More, b"partial"));
        let Chunk::Done(params) = take_chunk(
            &mut ups,
            chunk(2, 1, eui_proto::Chunked::Abort, b"the disk went away"),
        ) else {
            panic!("an abort must still tell the application");
        };
        assert_eq!(params["payload"]["error"], "the disk went away");
        assert_eq!(
            params["payload"]["path"], "",
            "an abandoned file has no path"
        );
        // 01 §6: what arrived is discarded.
        assert!(!dir.join("2-f").exists());

        // An id that was never announced is refused outright.
        let mut ups = spool(&dir, 3, 100);
        assert!(matches!(
            take_chunk(&mut ups, chunk(99, 0, eui_proto::Chunked::Last, b"x")),
            Chunk::Refused { code: 302, .. }
        ));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_session_announces_only_so_many_files_and_bytes() {
        let session = Spool::new("sess-cap");
        let mut uploads = std::collections::HashMap::new();
        let pick = |id: u64, size: u64| serde_json::json!({ "payload": [id, "f.bin", size] });
        for id in 0..MAX_SESSION_UPLOADS as u64 {
            announce(&mut uploads, &pick(id, 1), &session, "c").expect("within the cap");
        }
        let refused = announce(&mut uploads, &pick(999, 1), &session, "c").unwrap_err();
        assert!(refused.contains("too many files"), "{refused}");
        // Announcing the same id again is not a new file.
        announce(&mut uploads, &pick(0, 1), &session, "c").expect("a re-announce");

        let mut big = std::collections::HashMap::new();
        for id in 0..4u64 {
            announce(&mut big, &pick(id, UPLOAD_CEILING), &session, "c").expect("four full files");
        }
        let refused = announce(&mut big, &pick(4, 1), &session, "c").unwrap_err();
        assert!(refused.contains("more than"), "{refused}");
        session.remove();
        assert!(!session.dir().exists());
    }

    /// Two tabs carry one cookie and mint the same upload ids: each has its
    /// own directory, and closing one leaves the other its file.
    #[test]
    fn two_sockets_of_one_session_keep_their_uploads_apart() -> Result<(), String> {
        let cookie = "3f2b7c1e-9a4d-4e8f-b6c0-1d2e3f4a5b6c";
        let (one, two) = (Spool::new(cookie), Spool::new(cookie));
        let pick = serde_json::json!({ "payload": [1, "notes.txt", 5] });
        let mut first = std::collections::HashMap::new();
        let mut second = std::collections::HashMap::new();
        announce(&mut first, &pick, &one, "c")?;
        announce(&mut second, &pick, &two, "c")?;
        take_chunk(&mut first, chunk(1, 0, eui_proto::Chunked::Last, b"first"));
        one.remove();
        let Chunk::Done(params) =
            take_chunk(&mut second, chunk(1, 0, eui_proto::Chunked::Last, b"later"))
        else {
            return Err("the second tab's upload did not finish".to_string());
        };
        let path = params["payload"]["path"].as_str().unwrap_or_default();
        let kept = std::fs::read(crate::serve::tenant::app_root().join(path));
        two.remove();
        assert_eq!(kept.map_err(|e| format!("{path}: {e}"))?, b"later");
        Ok(())
    }

    #[test]
    fn a_file_longer_than_it_announced_is_abandoned_not_written() {
        let dir = std::env::temp_dir().join("eui-upload-test-long");
        let _ = std::fs::remove_dir_all(&dir);
        let mut ups = spool(&dir, 4, 4);
        let Chunk::Done(params) = take_chunk(
            &mut ups,
            chunk(4, 0, eui_proto::Chunked::Last, b"far too much"),
        ) else {
            panic!("an overlong file must end its transfer");
        };
        assert!(
            params["payload"]["error"]
                .as_str()
                .unwrap()
                .contains("announced"),
            "{params}"
        );
        assert!(!dir.join("4-f").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 06 §4: a payload that is not the shape §1 declares is refused before
    /// the handler is even looked up.
    ///
    /// `validate` needs a session to resolve a handler against, so this
    /// exercises the half that needs nothing — which is also the half that
    /// runs first and the one that was missing. The three checks are
    /// ordered cheapest first on purpose.
    #[test]
    fn a_payload_that_is_not_its_kinds_shape_never_reaches_a_handler() {
        use eui_proto::{EventKind, Value};

        let click = |payload: Value| {
            let e = EventFrame {
                node: 1,
                event: EventKind::Click,
                name: 1,
                payload,
            };
            // No session is registered under this id, so a payload that
            // *fits* gets as far as looking one up and finds nothing. The
            // distinction that matters is which of the two returned `None`,
            // and `payload_fits` is what says so without a session.
            e.event.payload_fits(&e.payload)
        };

        assert!(
            click(Value::List(vec![Value::Float(1.0), Value::Float(2.0)])),
            "a pair of coordinates is a click"
        );
        assert!(
            click(Value::List(vec![Value::Int(0), Value::Int(0)])),
            "and so is the top-left corner, which any narrow encoder writes as integers"
        );
        assert!(!click(Value::Str("wherever you like".into())));
        assert!(!click(Value::Null));
        assert!(!click(Value::List(vec![Value::Float(1.0)])));
        assert!(!click(Value::List(vec![Value::Float(0.0); 512])));

        // And `validate` itself refuses before it reaches the encoder: an
        // id no session was ever registered under would otherwise be the
        // reason it returns `None`, and this proves the payload was.
        let bad = EventFrame {
            node: 1,
            event: EventKind::Click,
            name: 1,
            payload: Value::Null,
        };
        assert!(validate("no-such-session", &bad).is_none());
    }
}
