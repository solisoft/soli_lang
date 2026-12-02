use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::sync::Mutex;
use std::time::Duration;

const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
const IO_TIMEOUT: Duration = Duration::from_secs(5);
/// The largest value read, SoliKV's own limit: a length out of a broken answer
/// is not allocated.
const MAX_BULK: i64 = 512 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq)]
pub enum RespValue {
    SimpleString(String),
    Integer(i64),
    BulkString(String),
    Null,
    Array(Vec<RespValue>),
}

impl RespValue {
    pub fn as_i64(&self) -> Option<i64> {
        match self {
            RespValue::Integer(i) => Some(*i),
            RespValue::BulkString(s) => s.parse().ok(),
            _ => None,
        }
    }

    pub fn as_str(&self) -> Option<&str> {
        match self {
            RespValue::SimpleString(s) | RespValue::BulkString(s) => Some(s),
            _ => None,
        }
    }

    pub fn to_json(&self) -> serde_json::Value {
        match self {
            RespValue::SimpleString(s) => serde_json::Value::String(s.clone()),
            RespValue::Integer(i) => serde_json::json!(*i),
            RespValue::BulkString(s) => serde_json::Value::String(s.clone()),
            RespValue::Null => serde_json::Value::Null,
            RespValue::Array(items) => {
                serde_json::Value::Array(items.iter().map(|v| v.to_json()).collect())
            }
        }
    }
}

pub fn encode_command(args: &[&str]) -> Vec<u8> {
    let mut buf = Vec::with_capacity(64);
    buf.extend_from_slice(format!("*{}\r\n", args.len()).as_bytes());
    for arg in args {
        buf.extend_from_slice(format!("${}\r\n", arg.len()).as_bytes());
        buf.extend_from_slice(arg.as_bytes());
        buf.extend_from_slice(b"\r\n");
    }
    buf
}

fn read_line(reader: &mut BufReader<&TcpStream>) -> Result<String, String> {
    let mut line = String::new();
    reader
        .read_line(&mut line)
        .map_err(|e| format!("RESP read error: {}", e))?;
    // The connection closed inside the line: `:12` is not the answer `:1234`.
    if !line.is_empty() && !line.ends_with("\r\n") {
        return Err("SoliKV closed the connection inside its answer".to_string());
    }
    line.truncate(line.len().saturating_sub(2));
    Ok(line)
}

fn read_resp(reader: &mut BufReader<&TcpStream>) -> Result<RespValue, String> {
    let line = read_line(reader)?;
    if line.is_empty() {
        return Err("SoliKV closed the connection without an answer".to_string());
    }

    let (prefix, payload) = line.split_at(1);
    match prefix {
        "+" => Ok(RespValue::SimpleString(payload.to_string())),
        "-" => Err(payload.to_string()),
        ":" => {
            let i = payload
                .parse::<i64>()
                .map_err(|e| format!("RESP integer parse error: {}", e))?;
            Ok(RespValue::Integer(i))
        }
        "$" => {
            let len = payload
                .parse::<i64>()
                .map_err(|e| format!("RESP bulk length error: {}", e))?;
            if len < 0 {
                return Ok(RespValue::Null);
            }
            if len > MAX_BULK {
                return Err(format!("RESP: a {len} byte value is over the limit"));
            }
            let len = len as usize;
            let mut buf = vec![0u8; len + 2]; // +2 for \r\n
            reader
                .read_exact(&mut buf)
                .map_err(|e| format!("RESP bulk read error: {}", e))?;
            if buf[len..] != *b"\r\n" {
                return Err("RESP: a value of another length than announced".to_string());
            }
            buf.truncate(len);
            let s = String::from_utf8(buf).map_err(|e| format!("RESP UTF-8 error: {}", e))?;
            Ok(RespValue::BulkString(s))
        }
        "*" => {
            let count = payload
                .parse::<i64>()
                .map_err(|e| format!("RESP array length error: {}", e))?;
            if count < 0 {
                return Ok(RespValue::Null);
            }
            // The count is the server's word, not a size to allocate.
            let mut items = Vec::with_capacity(count.min(1024) as usize);
            for _ in 0..count {
                items.push(read_resp(reader)?);
            }
            Ok(RespValue::Array(items))
        }
        _ => Err(format!("RESP: unknown type byte '{}'", prefix)),
    }
}

/// Whether an idle connection can carry a command. One the server closed (a
/// restart, an idle limit) accepts the write and fails at the read, when
/// nobody can tell whether the command ran; one with bytes to read holds the
/// answer of another command.
fn still_open(conn: &TcpStream) -> bool {
    if conn.set_nonblocking(true).is_err() {
        return false;
    }
    let idle = matches!(
        conn.peek(&mut [0u8; 1]),
        Err(e) if e.kind() == std::io::ErrorKind::WouldBlock
    );
    idle && conn.set_nonblocking(false).is_ok()
}

pub struct RespPool {
    connections: Mutex<Vec<TcpStream>>,
    host: String,
    port: u16,
    auth_token: Option<String>,
}

impl RespPool {
    pub fn new(host: String, port: u16, auth_token: Option<String>) -> Self {
        Self {
            connections: Mutex::new(Vec::new()),
            host,
            port,
            auth_token,
        }
    }

    fn create_connection(&self) -> Result<TcpStream, String> {
        use std::net::ToSocketAddrs;
        let addr_str = format!("{}:{}", self.host, self.port);
        // Each address in turn: `localhost` is often ::1 first, and a SoliKV
        // bound to 127.0.0.1 refuses there.
        let mut stream = Err(format!("SoliKV: no addresses for '{}'", addr_str));
        for sock_addr in addr_str
            .to_socket_addrs()
            .map_err(|e| format!("SoliKV resolve error '{}': {}", addr_str, e))?
        {
            stream = TcpStream::connect_timeout(&sock_addr, CONNECT_TIMEOUT)
                .map_err(|e| format!("SoliKV connect error ({}): {}", addr_str, e));
            if stream.is_ok() {
                break;
            }
        }
        let stream = stream?;

        stream
            .set_read_timeout(Some(IO_TIMEOUT))
            .map_err(|e| format!("SoliKV set_read_timeout: {}", e))?;
        stream
            .set_write_timeout(Some(IO_TIMEOUT))
            .map_err(|e| format!("SoliKV set_write_timeout: {}", e))?;
        stream
            .set_nodelay(true)
            .map_err(|e| format!("SoliKV set_nodelay: {}", e))?;

        // AUTH if token is configured
        if let Some(token) = &self.auth_token {
            let cmd = encode_command(&["AUTH", token]);
            (&stream)
                .write_all(&cmd)
                .map_err(|e| format!("SoliKV AUTH write: {}", e))?;
            let mut reader = BufReader::new(&stream);
            match read_resp(&mut reader) {
                Ok(_) => {}
                Err(e) => return Err(format!("SoliKV AUTH failed: {}", e)),
            }
        }

        Ok(stream)
    }

    fn get(&self) -> Result<TcpStream, String> {
        if let Ok(mut pool) = self.connections.lock() {
            while let Some(conn) = pool.pop() {
                if still_open(&conn) {
                    return Ok(conn);
                }
            }
        }
        self.create_connection()
    }

    fn put(&self, conn: TcpStream) {
        if let Ok(mut pool) = self.connections.lock() {
            if pool.len() < 32 {
                pool.push(conn);
            }
            // else drop the connection
        }
    }

    pub fn execute(&self, args: &[&str]) -> Result<RespValue, String> {
        let encoded = encode_command(args);

        let mut conn = self.get()?;

        // Try to write; on failure, reconnect once
        if (&conn).write_all(&encoded).is_err() {
            conn = self.create_connection()?;
            (&conn)
                .write_all(&encoded)
                .map_err(|e| format!("SoliKV write error: {}", e))?;
        }

        let mut reader = BufReader::new(&conn);
        match read_resp(&mut reader) {
            Ok(val) => {
                self.put(conn);
                Ok(val)
            }
            Err(e) => Err(e),
        }
    }
}
