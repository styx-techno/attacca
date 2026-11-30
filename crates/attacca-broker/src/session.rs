//! One live connection to a Core: handshake, request/response correlation,
//! `DEFMETHOD` bookkeeping, and the object graph the Core pushes.
//!
//! Resource hygiene (Roon's CTO warned that misbehaving clients can leak
//! memory or CPU in the Core): a session subscribes to nothing beyond the
//! root service, acknowledges every server request that asks for it, and is
//! meant to be short-lived. Dropping a [`Session`] closes the socket, which
//! ends the Core-side session and everything it holds.

use crate::frame::{cmd, encode_request, encode_response, Frame, FrameParser};
use crate::graph::{Graph, Value};
use crate::handshake;
use crate::wire::{Reader, Writer};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::sync::{mpsc, oneshot, Notify};
use tokio::task::JoinHandle;

pub const PORT: u16 = 9332;

/// The root service; resolving it makes the Core push the object graph.
const ROOT_SERVICE_GUID: [u8; 16] = [
    0xbc, 0xd3, 0x6e, 0x84, 0x78, 0xa3, 0xe1, 0x11, 0xb2, 0x72, 0x5b, 0x4a, 0x61, 0x88, 0x70, 0x9b,
];

const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("connection failed: {0}")]
    Io(#[from] std::io::Error),
    #[error("handshake failed: {0}")]
    Handshake(String),
    #[error("timed out: {0}")]
    Timeout(&'static str),
    #[error("connection closed")]
    Closed,
    #[error("call failed with status \"{0}\"")]
    Status(String),
    #[error("protocol error: {0}")]
    Protocol(String),
    #[error("not supported by this Core: {0}")]
    Unsupported(String),
}

type Reply = Result<Vec<u8>, Error>;

/// A by-value type's members as the client declared them.
type Schema = Vec<(String, i32)>;

struct Pending {
    chunks: Vec<u8>,
    tx: oneshot::Sender<Reply>,
}

struct Shared {
    graph: Mutex<Graph>,
    pending: Mutex<HashMap<u32, Pending>>,
    methods: Mutex<HashMap<String, u32>>,
    /// Client-declared by-value types: name → (id, schema).
    types: Mutex<HashMap<String, (u32, Schema)>>,
    next_rid: AtomicU32,
    changed: Notify,
    closed: AtomicBool,
}

pub struct Session {
    out: mpsc::UnboundedSender<Vec<u8>>,
    shared: Arc<Shared>,
    tasks: [JoinHandle<()>; 2],
}

impl Drop for Session {
    fn drop(&mut self) {
        for t in &self.tasks {
            t.abort();
        }
    }
}

/// A method call's outcome: the status was "Success"; `payload` is the
/// return value (if the method has one).
pub struct CallResult {
    pub payload: Vec<u8>,
}

fn split_status(body: &[u8]) -> Result<(String, Vec<u8>), Error> {
    let mut r = Reader::new(body);
    let status = r
        .string()
        .map_err(|e| Error::Protocol(format!("response status: {e}")))?
        .unwrap_or_default();
    Ok((status, r.rest().to_vec()))
}

impl Session {
    /// Connect, handshake, and resolve the root service so the graph starts
    /// streaming. `client_name` is shown nowhere we know of, but is sent the
    /// way the official client sends its host name.
    pub async fn connect(
        host: &str,
        server_broker_id: [u8; 16],
        client_name: &str,
    ) -> Result<Session, Error> {
        let mut stream = tokio::time::timeout(HANDSHAKE_TIMEOUT, TcpStream::connect((host, PORT)))
            .await
            .map_err(|_| Error::Timeout("TCP connect"))??;
        stream.set_nodelay(true).ok();

        let mut client_id = [0u8; 16];
        getrandom::fill(&mut client_id).map_err(|e| Error::Handshake(e.to_string()))?;

        let leftover = tokio::time::timeout(
            HANDSHAKE_TIMEOUT,
            handshake_io(&mut stream, &server_broker_id, &client_id, client_name),
        )
        .await
        .map_err(|_| Error::Timeout("handshake"))??;

        let shared = Arc::new(Shared {
            graph: Mutex::new(Graph::default()),
            pending: Mutex::new(HashMap::new()),
            methods: Mutex::new(HashMap::new()),
            types: Mutex::new(HashMap::new()),
            // rid 1 was the ConnectRequest.
            next_rid: AtomicU32::new(2),
            changed: Notify::new(),
            closed: AtomicBool::new(false),
        });
        let (out_tx, mut out_rx) = mpsc::unbounded_channel::<Vec<u8>>();
        let (mut rd, mut wr) = stream.into_split();

        let writer = tokio::spawn(async move {
            while let Some(buf) = out_rx.recv().await {
                if wr.write_all(&buf).await.is_err() {
                    break;
                }
            }
            let _ = wr.shutdown().await;
        });

        let rshared = shared.clone();
        let rout = out_tx.clone();
        let reader = tokio::spawn(async move {
            let mut parser = FrameParser::default();
            let mut buf = vec![0u8; 64 * 1024];
            let mut first = Some(leftover);
            loop {
                let chunk: Vec<u8> = match first.take() {
                    Some(l) => l,
                    None => match rd.read(&mut buf).await {
                        Ok(0) | Err(_) => break,
                        Ok(n) => buf[..n].to_vec(),
                    },
                };
                let frames = match parser.push(&chunk) {
                    Ok(f) => f,
                    Err(e) => {
                        tracing::warn!("broker: unparseable stream, closing: {e}");
                        break;
                    }
                };
                let mut touched = false;
                for f in frames {
                    touched |= handle_frame(&rshared, &rout, f);
                }
                if touched {
                    rshared.changed.notify_waiters();
                }
            }
            rshared.closed.store(true, Ordering::SeqCst);
            for (_, p) in rshared.pending.lock().unwrap().drain() {
                let _ = p.tx.send(Err(Error::Closed));
            }
            rshared.changed.notify_waiters();
        });

        let session = Session {
            out: out_tx,
            shared,
            tasks: [reader, writer],
        };
        session.get_service(&ROOT_SERVICE_GUID).await?;
        Ok(session)
    }

    pub fn is_closed(&self) -> bool {
        self.shared.closed.load(Ordering::SeqCst)
    }

    fn send(&self, bytes: Vec<u8>) -> Result<(), Error> {
        if self.is_closed() {
            return Err(Error::Closed);
        }
        self.out.send(bytes).map_err(|_| Error::Closed)
    }

    async fn request(&self, command: u8, body: &[u8]) -> Reply {
        let rid = self.shared.next_rid.fetch_add(1, Ordering::SeqCst) & 0x7fff_ffff;
        let (tx, rx) = oneshot::channel();
        self.shared.pending.lock().unwrap().insert(
            rid,
            Pending {
                chunks: Vec::new(),
                tx,
            },
        );
        if let Err(e) = self.send(encode_request(command, Some(rid), body)) {
            self.shared.pending.lock().unwrap().remove(&rid);
            return Err(e);
        }
        match tokio::time::timeout(REQUEST_TIMEOUT, rx).await {
            Ok(Ok(reply)) => reply,
            Ok(Err(_)) => Err(Error::Closed),
            Err(_) => {
                self.shared.pending.lock().unwrap().remove(&rid);
                Err(Error::Timeout("request"))
            }
        }
    }

    async fn get_service(&self, guid: &[u8; 16]) -> Result<u64, Error> {
        let body = self.request(cmd::GETSVC, guid).await?;
        let (status, rest) = split_status(&body)?;
        if !is_success(&status) {
            return Err(Error::Status(status));
        }
        Reader::new(&rest)
            .flex_long()
            .map_err(|e| Error::Protocol(format!("service id: {e}")))
    }

    /// Local method id for a signature; declares it (DEFMETHOD) on first use.
    /// The Core resolves methods by this string, so a signature it does not
    /// know is silently ignored — callers verify effects separately.
    fn method_id(&self, signature: &str) -> Result<u32, Error> {
        let mut methods = self.shared.methods.lock().unwrap();
        if let Some(id) = methods.get(signature) {
            return Ok(*id);
        }
        let id = methods.len() as u32 + 1;
        let mut w = Writer::new();
        w.flex_int(id as i32).string(signature);
        self.send(encode_request(cmd::DEFMETHOD, None, &w.into_bytes()))?;
        methods.insert(signature.to_owned(), id);
        Ok(id)
    }

    /// Declare a by-value struct type (DEFTYPE) once per session and return
    /// its client-side id. The Core matches members by name; the schema for a
    /// name must stay identical within a session, since field indexes refer
    /// to it.
    pub fn define_type(&self, name: &str, members: &[(&str, i32)]) -> Result<u32, Error> {
        let schema: Vec<(String, i32)> = members.iter().map(|(m, t)| (m.to_string(), *t)).collect();
        let mut types = self.shared.types.lock().unwrap();
        if let Some((id, existing)) = types.get(name) {
            if *existing != schema {
                return Err(Error::Protocol(format!("incompatible schema for {name}")));
            }
            return Ok(*id);
        }
        let id = types.len() as u32 + 1;
        let mut w = Writer::new();
        w.flex_int(id as i32).string(name).flex_int(members.len() as i32);
        for (m, t) in members {
            w.string(m).flex_int(*t);
        }
        self.send(encode_request(cmd::DEFTYPE, None, &w.into_bytes()))?;
        types.insert(name.to_owned(), (id, schema));
        Ok(id)
    }

    /// An inline by-value struct argument: `flexLong(1) + flexInt(typeId) +
    /// flexInt(len) + (flexInt(index) + value)* + 0`. `fields` pairs a
    /// 1-based member index with its pre-encoded value.
    pub fn inline_struct(
        &self,
        name: &str,
        members: &[(&str, i32)],
        fields: &[(u32, Vec<u8>)],
    ) -> Result<Vec<u8>, Error> {
        let id = self.define_type(name, members)?;
        Ok(crate::wire::inline_struct(id, fields))
    }

    fn call_body(&self, oid: u64, signature: &str, args: &[u8]) -> Result<Vec<u8>, Error> {
        let mid = self.method_id(signature)?;
        let mut w = Writer::new();
        w.flex_long(oid).flex_int(mid as i32).raw(args);
        Ok(w.into_bytes())
    }

    /// Call a method that takes a `ResultCallback` (the Core answers).
    pub async fn call(&self, oid: u64, signature: &str, args: &[u8]) -> Result<CallResult, Error> {
        let body = self.call_body(oid, signature, args)?;
        let reply = self.request(cmd::CALL, &body).await?;
        let (status, payload) = split_status(&reply)?;
        tracing::debug!(
            "broker: {signature} on {oid} -> status {status:?}, {} byte(s) {}",
            payload.len(),
            crate::hex_preview(&payload, 64)
        );
        if !is_success(&status) {
            return Err(Error::Status(status));
        }
        Ok(CallResult { payload })
    }

    /// Call a fire-and-forget method (no callback parameter, no answer).
    pub fn call_no_reply(&self, oid: u64, signature: &str, args: &[u8]) -> Result<(), Error> {
        tracing::debug!("broker: {signature} on {oid} (no reply) args {}", crate::hex_preview(args, 64));
        let body = self.call_body(oid, signature, args)?;
        self.send(encode_request(cmd::CALL, None, &body))
    }

    /// Run `f` against the graph.
    pub fn with_graph<R>(&self, f: impl FnOnce(&Graph) -> R) -> R {
        f(&self.shared.graph.lock().unwrap())
    }

    /// Wait until `pred` holds for the graph, or `timeout` passes.
    pub async fn wait_for(&self, timeout: Duration, pred: impl Fn(&Graph) -> bool) -> bool {
        let deadline = tokio::time::Instant::now() + timeout;
        loop {
            let notified = self.shared.changed.notified();
            if self.with_graph(&pred) {
                return true;
            }
            if self.is_closed() {
                return false;
            }
            if tokio::time::timeout_at(deadline, notified).await.is_err() {
                return self.with_graph(&pred);
            }
        }
    }

    /// Wait until the graph has stopped changing for `quiet`, at most `max`.
    pub async fn settle(&self, quiet: Duration, max: Duration) {
        let deadline = tokio::time::Instant::now() + max;
        loop {
            let notified = self.shared.changed.notified();
            let until = (tokio::time::Instant::now() + quiet).min(deadline);
            if tokio::time::timeout_at(until, notified).await.is_err()
                || tokio::time::Instant::now() >= deadline
            {
                return;
            }
        }
    }

    /// Decode a return value against the current graph.
    pub fn decode_return(&self, payload: &[u8]) -> Result<Value, Error> {
        self.with_graph(|g| g.decode_return(payload))
            .map_err(|e| Error::Protocol(format!("return value: {e}")))
    }
}

fn is_success(status: &str) -> bool {
    status.is_empty() || status == "Success"
}

/// Returns any bytes that arrived after the ConnectRequest was sent; they
/// already belong to the remoting stream.
async fn handshake_io(
    stream: &mut TcpStream,
    server_id: &[u8; 16],
    client_id: &[u8; 16],
    client_name: &str,
) -> Result<Vec<u8>, Error> {
    stream.write_all(&handshake::hello(server_id, client_id)).await?;
    let mut pending = Vec::new();
    let mut step = 1;
    let mut buf = [0u8; 4096];
    loop {
        // Consume complete records; TCP may split or coalesce them.
        loop {
            match step {
                1 | 2 => {
                    if pending.len() < handshake::ACK_LEN {
                        break;
                    }
                    if &pending[..4] != handshake::MAGIC {
                        return Err(Error::Handshake(
                            "unexpected reply (is this a Roon Core on 9332?)".into(),
                        ));
                    }
                    match (step, pending[5]) {
                        (1, 0x80) => {
                            pending.drain(..handshake::ACK_LEN);
                            stream.write_all(&handshake::protocol_request()).await?;
                            step = 2;
                        }
                        (2, 0x82) => {
                            if pending.len() < handshake::SESSION_LEN {
                                break;
                            }
                            pending.drain(..handshake::SESSION_LEN);
                            stream
                                .write_all(&handshake::connect_request(client_id, client_name))
                                .await?;
                            step = 3;
                        }
                        (s, code) => {
                            return Err(Error::Handshake(format!(
                                "Core refused at step {s} (code 0x{code:02x}); \
                                 wrong broker id or changed protocol"
                            )))
                        }
                    }
                }
                _ => {
                    // The first bytes after the ConnectRequest are the
                    // ConnectResponse: remoting is live.
                    if !pending.is_empty() {
                        return Ok(pending);
                    }
                    break;
                }
            }
        }
        let n = stream.read(&mut buf).await?;
        if n == 0 {
            return Err(Error::Handshake(format!(
                "Core closed the connection at step {step}"
            )));
        }
        pending.extend_from_slice(&buf[..n]);
    }
}

/// Returns whether the graph changed.
fn handle_frame(shared: &Shared, out: &mpsc::UnboundedSender<Vec<u8>>, f: Frame) -> bool {
    tracing::trace!(
        "broker <- {} cmd={} rid={:?} final={} len={} {}",
        if f.is_response { "resp" } else { "req " },
        f.cmd,
        f.rid,
        f.is_final,
        f.body.len(),
        crate::hex_preview(&f.body, 48)
    );
    if f.is_response {
        let Some(rid) = f.rid else { return false };
        let mut pending = shared.pending.lock().unwrap();
        if let Some(p) = pending.get_mut(&rid) {
            p.chunks.extend_from_slice(&f.body);
            if f.is_final {
                if let Some(p) = pending.remove(&rid) {
                    let _ = p.tx.send(Ok(p.chunks));
                }
            }
        }
        return false;
    }
    let touched = f.cmd != cmd::PING && shared.graph.lock().unwrap().ingest(&f);
    // The Core expects an (empty) answer to every request that carries an id
    // — pings, flushes, pushes. Leaving them unanswered is the kind of
    // misbehaviour that makes the Core hold resources.
    if let Some(rid) = f.rid {
        let _ = out.send(encode_response(rid, &[]));
    }
    touched
}
