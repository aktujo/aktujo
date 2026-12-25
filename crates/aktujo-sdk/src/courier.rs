// SPDX-License-Identifier: MIT
//! Fetching and bringing originals without holding the workspace (`docs/rfc/0011-servers-and-accounts.md`).
//!
//! A server keeps no originals itself: its relay does, in object storage perhaps, which may be slow or not answer at all.
//! Many people ask one workspace, so nobody may hold it meanwhile. kernoid's engine signs a request and sends it in one
//! step, while it is held. Between the two stands the [`Courier`]: it takes note of the requests about originals
//! instead of sending them; they are sent once the workspace is free, and then what needed them is done again with the
//! answers at hand.
//!
//! A person's own workspace has its originals on the device and no courier: there everything here works at once.

use std::{
    collections::BTreeMap,
    mem,
    ops::{Deref, DerefMut},
    sync::{Arc, Mutex, MutexGuard},
};

use kernoid_spaces::{SyncError, transport::Transport};

use crate::{AppError, Sha256Hash, SpaceId, StreamId, Workspace};

/// What the addresses of originals at a relay have, and no others.
const ORIGINALS: &str = "/originals/";
/// How often an original is sealed again whose stream got a new key before it arrived.
const ATTEMPTS: usize = 3;

type Answer = Result<(u16, Vec<u8>), String>;
/// What came back, by the address asked.
type Answers = BTreeMap<String, Answer>;

/// A request the engine made and signed, not sent yet.
struct Request {
    method: String,
    url: String,
    headers: Vec<(String, String)>,
    body: Option<Vec<u8>>,
}

/// What becomes of requests about originals now.
#[derive(Default)]
enum Now {
    /// They are sent, as all others.
    #[default]
    Sent,
    /// Those that fetch are answered from here, or noted.
    Fetching { answers: Answers, asked: Vec<Request> },
    /// Those that bring are noted, and taken for done.
    Bringing(Vec<Request>),
}

/// The way of a server's workspace to its relay.
pub(crate) struct Courier {
    relay: Arc<dyn Transport>,
    now: Mutex<Now>,
}

/// Ends what the courier does with requests, also when the work panicked.
struct Until<'a>(&'a Courier);

impl Drop for Until<'_> {
    fn drop(&mut self) {
        *self.0.now() = Now::Sent;
    }
}

impl Courier {
    pub(crate) fn new(relay: Arc<dyn Transport>) -> Self {
        Courier { relay, now: Mutex::default() }
    }

    fn now(&self) -> MutexGuard<'_, Now> {
        self.now.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Whether what is missing is noted now, to be asked for later.
    pub(crate) fn is_fetching(&self) -> bool {
        matches!(*self.now(), Now::Fetching { .. })
    }

    fn deliver(&self, request: Request) -> Answer {
        let headers: Vec<(&str, &str)> = request.headers.iter().map(|(n, v)| (n.as_str(), v.as_str())).collect();
        self.relay.send(&request.method, &request.url, &headers, request.body)
    }
}

impl Transport for Courier {
    fn send(&self, method: &str, url: &str, headers: &[(&str, &str)], body: Option<Vec<u8>>) -> Answer {
        if url.contains(ORIGINALS) {
            let request = |body| Request {
                method: method.to_owned(),
                url: url.to_owned(),
                headers: headers.iter().map(|(n, v)| ((*n).to_owned(), (*v).to_owned())).collect(),
                body,
            };
            match (&mut *self.now(), method) {
                (Now::Fetching { answers, asked }, "GET") => {
                    if let Some(answer) = answers.get(url) {
                        return answer.clone();
                    }
                    if !asked.iter().any(|other| other.url == url) {
                        asked.push(request(body));
                    }
                    return Err("asked once the workspace is free".into());
                }
                (Now::Bringing(noted), "PUT") => {
                    noted.push(request(body));
                    return Ok((201, Vec::new()));
                }
                _ => {}
            }
        }
        self.relay.send(method, url, headers, body)
    }
}

/// Does `work`, which reads originals, with the workspace that `lock` gives, and fetches those from the relay while
/// nobody holds it. For that `work` may be done more than once: it finds out what it needs, and is done again when that
/// is there. It must change nothing before it has everything.
pub fn fetching<W: Deref<Target = Workspace>, T, E>(
    lock: impl Fn() -> W,
    work: impl Fn(&Workspace) -> Result<T, E>,
) -> Result<T, E> {
    let mut known = Answers::new();
    loop {
        let (courier, asked) = {
            let workspace = lock();
            let Some(courier) = workspace.courier.clone() else { return work(&workspace) };
            *courier.now() = Now::Fetching { answers: mem::take(&mut known), asked: Vec::new() };
            let until = Until(&courier);
            let result = work(&workspace);
            let noted = mem::take(&mut *courier.now());
            drop(until);
            let Now::Fetching { answers, asked } = noted else { return result };
            if asked.is_empty() {
                return result;
            }
            known = answers;
            (courier, asked)
        };
        for request in asked {
            let url = request.url.clone();
            known.insert(url, courier.deliver(request));
        }
    }
}

/// An original sealed for its stream, on its way to the relay.
pub(crate) struct Sealed {
    hash: Sha256Hash,
    parts: Vec<Sha256Hash>,
    noted: Vec<Request>,
    courier: Option<Arc<Courier>>,
}

impl Sealed {
    /// Brings it to the relay. False: its stream has a new key, with which it is to be sealed again.
    fn bring(&mut self) -> Result<bool, AppError> {
        let Some(courier) = &self.courier else { return Ok(true) };
        for request in mem::take(&mut self.noted) {
            let (status, answer) = courier.deliver(request).map_err(SyncError::Unreachable)?;
            if matches!(status, 200 | 201) {
                continue;
            }
            let said: serde_json::Value = serde_json::from_slice(&answer).unwrap_or_default();
            if said["code"] == "generation" {
                return Ok(false);
            }
            let message = match said["error"].as_str() {
                Some(message) => message.to_owned(),
                None => String::from_utf8_lossy(&answer).into_owned(),
            };
            return Err(SyncError::Refused { status, code: None, message }.into());
        }
        Ok(true)
    }
}

/// Seals bytes as an original of a stream and brings them to the relay while nobody holds the workspace. Nothing names
/// them yet: [`Workspace::note_original`] does.
pub(crate) fn bring<W: DerefMut<Target = Workspace>>(
    lock: impl Fn() -> W,
    space: &SpaceId,
    stream: &StreamId,
    bytes: &[u8],
) -> Result<Sealed, AppError> {
    for _ in 0..ATTEMPTS {
        let mut sealed = lock().seal_original(space, stream, bytes)?;
        if sealed.bring()? {
            return Ok(sealed);
        }
    }
    Err(SyncError::State("the stream of the original gets one new key after another; try again".into()).into())
}

impl Workspace {
    /// Seals bytes as an original of a stream. With a courier they have not left yet; without, they are kept.
    fn seal_original(&mut self, space: &SpaceId, stream: &StreamId, bytes: &[u8]) -> Result<Sealed, AppError> {
        let hash = Sha256Hash::of(bytes);
        let Some(courier) = self.courier.clone() else {
            let parts = self.streams.put_original(space, stream, bytes)?;
            return Ok(Sealed { hash, parts, noted: Vec::new(), courier: None });
        };
        *courier.now() = Now::Bringing(Vec::new());
        let until = Until(&courier);
        let parts = self.streams.put_original(space, stream, bytes);
        let noted = match mem::take(&mut *courier.now()) {
            Now::Bringing(noted) => noted,
            _ => Vec::new(),
        };
        drop(until);
        Ok(Sealed { hash, parts: parts?, noted, courier: Some(courier) })
    }
}

impl Sealed {
    /// Its SHA-256 before it was sealed, and the parts it is in.
    pub(crate) fn into_parts(self) -> (Sha256Hash, Vec<Sha256Hash>) {
        (self.hash, self.parts)
    }
}
