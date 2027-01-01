//! Browser client for this process's loopback inspector. The socket never
//! accepts a destination, DAP framing, arbitrary expressions or file paths.
use std::{
    io,
    net::{IpAddr, SocketAddr},
    path::{Path, PathBuf},
    time::Duration,
};

use super::{dev_routes, full, tenant, upgrade, Bytes, ResponseBody};
use futures_util::{SinkExt, StreamExt};
use hyper::{body::Incoming, Request, Response, StatusCode};
use serde_json::{json, Value};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::TcpStream,
    time::timeout,
};
use tokio_tungstenite::tungstenite::Message;

pub(super) fn upgrade(
    mut req: Request<Incoming>,
    peer: IpAddr,
    dev: bool,
) -> Response<ResponseBody> {
    let refuse = |status| {
        Response::builder()
            .status(status)
            .body(full(Bytes::new()))
            .unwrap()
    };
    let Some(address) = crate::dap::inspector_address() else {
        return refuse(StatusCode::NOT_FOUND);
    };
    if !dev
        || super::server_constants::is_production_env()
        || !dev_routes::is_local_dev_peer(peer, req.headers())
        || !dev_routes::is_local_dev_host_header(req.headers())
    {
        return refuse(StatusCode::NOT_FOUND);
    }
    if !req.headers().contains_key("origin")
        || !super::websocket_origin_allowed_from(req.headers(), peer)
    {
        return refuse(StatusCode::FORBIDDEN);
    }
    let slot = match upgrade::admit_websocket(peer, req.headers()) {
        Ok(slot) => slot,
        Err(response) => return *response,
    };
    let mut config = upgrade::default_websocket_config();
    config.max_message_size = Some(65536);
    let Ok((response, socket)) = hyper_tungstenite::upgrade(&mut req, Some(config)) else {
        return refuse(StatusCode::BAD_REQUEST);
    };
    let root = tenant::app_root();
    tenant::spawn(async move {
        let _slot = slot;
        // ignored: either side closing ends the session
        let _ = bridge(socket, address, root).await;
    });
    super::box_full(response)
}

fn sources(root: &Path) -> Vec<String> {
    let mut files = Vec::new();
    for dir in ["app", "lib", "config"] {
        let folder = root.join(dir);
        if folder.is_symlink() {
            continue;
        }
        for item in walkdir::WalkDir::new(folder)
            .max_depth(24)
            .into_iter()
            .filter_entry(|e| !e.file_name().to_string_lossy().starts_with('.'))
            .flatten()
        {
            if item.file_type().is_file() && item.path().extension().is_some_and(|ext| ext == "sl")
            {
                let Ok(path) = item.path().strip_prefix(root) else {
                    continue;
                };
                files.push(path.to_string_lossy().into_owned());
                if files.len() == 4096 {
                    break;
                }
            }
        }
        if files.len() >= 4096 {
            break;
        }
    }
    files.sort();
    files
}

async fn source(root: &Path, file: &str) -> Option<String> {
    let path = tokio::fs::canonicalize(root.join(file)).await.ok()?;
    if !path.starts_with(root) || path.extension()?.to_str()? != "sl" {
        return None;
    }
    let meta = tokio::fs::metadata(&path).await.ok()?;
    if !meta.is_file() || meta.len() > 512 * 1024 {
        return None;
    }
    tokio::fs::read_to_string(path).await.ok()
}

async fn read_frame(reader: &mut BufReader<tokio::net::tcp::OwnedReadHalf>) -> io::Result<String> {
    let mut header = String::new();
    reader.read_line(&mut header).await?;
    let size = header
        .trim()
        .strip_prefix("Content-Length: ")
        .and_then(|v| v.parse::<usize>().ok())
        .filter(|&n| n <= 4 * 1024 * 1024)
        .ok_or(io::ErrorKind::InvalidData)?;
    let mut newline = [0; 2];
    reader.read_exact(&mut newline).await?;
    if &newline != b"\r\n" {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let mut bytes = vec![0; size];
    reader.read_exact(&mut bytes).await?;
    String::from_utf8(bytes).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
}

async fn write_frame(
    writer: &mut tokio::net::tcp::OwnedWriteHalf,
    request: Value,
) -> io::Result<()> {
    let body = request.to_string();
    writer
        .write_all(format!("Content-Length: {}\r\n\r\n{}", body.len(), body).as_bytes())
        .await
}

type ResultBox<T> = Result<T, Box<dyn std::error::Error + Send + Sync>>;
async fn bridge(
    socket: hyper_tungstenite::HyperWebsocket,
    address: SocketAddr,
    root: PathBuf,
) -> ResultBox<()> {
    let mut ws = socket.await?;
    let Some(Ok(Message::Text(text))) = timeout(Duration::from_secs(10), ws.next()).await? else {
        return Ok(());
    };
    let auth: Value = serde_json::from_str(&text)?;
    let token = auth["token"].as_str().unwrap_or_default();
    if !dev_routes::constant_time_eq(token, dev_routes::dev_repl_auth_token()) {
        ws.send(Message::text(
            json!({"error":"Invalid dev token."}).to_string(),
        ))
        .await?;
        return Ok(());
    }
    if crate::debug::session::client_connected() {
        ws.send(Message::text(
            json!({"error":"Another debugger is attached."}).to_string(),
        ))
        .await?;
        return Ok(());
    }
    let root = tokio::fs::canonicalize(root).await?;
    let folder = root.clone();
    let files = tokio::task::spawn_blocking(move || sources(&folder)).await?;
    let stream = TcpStream::connect(address).await?;
    stream.set_nodelay(true)?;
    let (read, mut write) = stream.into_split();
    let mut reader = BufReader::new(read);
    write_frame(
        &mut write,
        json!({"type":"request","seq":0,"command":"attach","arguments":{"token":token}}),
    )
    .await?;
    let attached = timeout(Duration::from_secs(4), read_frame(&mut reader)).await??;
    if serde_json::from_str::<Value>(&attached)?["success"] != true {
        return Ok(());
    }
    ws.send(Message::text(
        json!({"event":"ready","files":files,"root":root}).to_string(),
    ))
    .await?;

    // Keep an incomplete DAP read alive across browser messages. Dropping
    // both TCP halves on any exit makes the adapter resume a paused worker.
    let mut frame = Box::pin(read_frame(&mut reader));
    let mut heartbeat = tokio::time::interval(Duration::from_secs(15));
    let mut last_seen = tokio::time::Instant::now();
    loop {
        let message = tokio::select! {
            data=&mut frame=>{
                let text=data?;
                drop(frame);
                frame=Box::pin(read_frame(&mut reader));
                Message::text(text)
            }
            _=heartbeat.tick()=>{
                if last_seen.elapsed()>Duration::from_secs(45){break;}
                Message::Ping(Default::default())
            }
            input=ws.next()=>{
                let Some(Ok(input))=input else {break};
                last_seen=tokio::time::Instant::now();
                let text=match input {
                    Message::Text(text)=>text,
                    Message::Pong(_)|Message::Ping(_)=>continue,
                    _=>break,
                };
                let request:Value=serde_json::from_str(&text)?;
                let Some(seq)=request["seq"].as_u64() else {break};
                let command=request["command"].as_str().unwrap_or_default();
                let args=&request["arguments"];
                let file=args["file"].as_str().unwrap_or_default();
                if matches!(command,"source"|"setBreakpoints") && !files.iter().any(|f| f==file) {break;}
                if command=="source" {
                    let content=source(&root,file).await;
                    Message::text(json!({"type":"response","request_seq":seq,"success":content.is_some(),
                        "message":"Source unavailable or over 512 KiB.","body":{"content":content}}).to_string())
                } else {
                    let arguments=match command {
                        "setBreakpoints"=>{
                            let lines:Vec<u32>=serde_json::from_value(args["lines"].clone())?;
                            let specs:Vec<_>=lines.into_iter().take(256).map(|line|json!({"line":line})).collect();
                            json!({"source":{"path":root.join(file)},"breakpoints":specs})
                        }
                        "scopes"=>json!({"frameId":args["frameId"].as_u64()}),
                        "variables"=>json!({"variablesReference":args["variablesReference"].as_u64(),
                            "start":args["start"].as_u64().unwrap_or(0),"count":50}),
                        "stackTrace"=>json!({"levels":100}),
                        "continue"|"next"|"stepIn"|"stepOut"|"pause"=>json!({"threadId":1}),
                        "disconnect"=>break,
                        _=>break,
                    };
                    timeout(Duration::from_secs(5),write_frame(&mut write,json!({"type":"request",
                        "seq":seq,"command":command,"arguments":arguments}))).await??;
                    continue;
                }
            }
        };
        timeout(Duration::from_secs(5), ws.send(message)).await??;
    }
    Ok(())
}
