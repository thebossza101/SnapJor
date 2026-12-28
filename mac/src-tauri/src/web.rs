//! The little both local HTTP servers share.
use crate::store::{err, Res};
use std::io::Read;
use std::sync::Arc;
use tiny_http::{Header, Request, Response, Server};

const WORKERS: usize = 4;

pub fn header<'a>(request: &'a Request, name: &'static str) -> &'a str {
    request.headers().iter().find(|h| h.field.equiv(name)).map_or("", |h| h.value.as_str())
}

pub fn token() -> Res<[u8; 32]> {
    let mut bytes = [0; 32];
    std::fs::File::open("/dev/urandom").and_then(|mut f| f.read_exact(&mut bytes)).map_err(err)?;
    Ok(bytes)
}

pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// `Ok(None)` when the body is over the limit.
pub fn body(request: &mut Request, limit: usize) -> Res<Option<Vec<u8>>> {
    let mut bytes = vec![];
    request.as_reader().take(limit as u64 + 1).read_to_end(&mut bytes).map_err(err)?;
    Ok((bytes.len() <= limit).then_some(bytes))
}

pub struct Reply {
    pub status: u16,
    pub kind: &'static str,
    pub body: String,
}

impl Reply {
    pub fn json(status: u16, value: serde_json::Value) -> Self {
        Self { status, kind: "application/json; charset=utf-8", body: value.to_string() }
    }
}

/// Answer requests until `server.unblock()` has been called once per worker (see `stop`).
pub fn serve(server: Arc<Server>, handle: impl Fn(&mut Request) -> Reply + Send + Sync + 'static) {
    let handle = Arc::new(handle);
    for _ in 0..WORKERS {
        let (server, handle) = (server.clone(), handle.clone());
        std::thread::spawn(move || {
            while let Ok(mut request) = server.recv() {
                let reply = handle(&mut request);
                let headers = [("Content-Type", reply.kind), ("Cache-Control", "no-store")];
                let headers = headers.iter().filter_map(|(k, v)| Header::from_bytes(*k, *v).ok()).collect();
                let len = reply.body.len();
                // A client that has gone away is no problem of ours.
                let _ = request.respond(Response::new(reply.status.into(), headers, std::io::Cursor::new(reply.body), Some(len), None));
            }
        });
    }
}

pub fn stop(server: &Server) {
    (0..WORKERS).for_each(|_| server.unblock());
}
