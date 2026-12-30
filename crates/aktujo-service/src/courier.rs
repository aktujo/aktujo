// SPDX-License-Identifier: MIT
//! Asking the relay without holding the workspace (`docs/rfc/0011-servers-and-accounts.md`).
//!
//! A server keeps no originals itself: its relay does, in object storage perhaps, which may be slow or not answer at all.
//! Many people ask one workspace, so nobody may hold it meanwhile. kernoid's engine signs a request and sends it in one
//! step, while it is held. Between the two stands the [`Courier`]: it takes note of the requests about originals
//! instead of sending them; they are sent once the workspace is free, and then what needed them is done again with the
//! answers at hand.
//!
//! A person's own workspace has its originals on the device: there everything about them works at once.
//!
//! Synchronising goes the same way, in every workspace ([`synchronise`]): the roster and what is new in the streams are
//! asked for while nobody holds the workspace, and it is held to take that in. kernoid's engine asks for all streams a
//! page at a time and does not tell which changed. So a pass finds out what it asks, a further one has the answers:
//!
//! - **The roster and requests to join** come before anything is taken in: without an answer at hand the pass breaks off,
//!   as it would without a connection.
//! - **What is new in the streams** ([`News::follow`]): where the answer is missing, the engine is told nothing of a
//!   stream. To the engine that means that the relay did not come to it – no position moves, nothing is lost –, and it goes
//!   on to the next. So one pass finds all pages, and none breaks off in the middle of what it takes in.
//! - **Everything else is sent at once:** whatever writes, and what is asked for once records were taken in.
//!
//! Taking a record in costs several writes, also one written here, which comes back from the relay with the next
//! synchronisation. So a pass takes in [`STEP`] of them, and everybody else has a turn before the next.
//!
//! An answer is used for the same stream and key only, from the position asked for or a later one. What is said of a
//! stream goes as soon as something is written into it, or the engine would miss there what was written after the
//! relay was asked, and say that the relay lost it.
//!
//! This rests on the engine of kernoid 0.13 keeping nothing but positions of what it read. One that notes that it has read
//! *everything* up to a place must not be told nothing: with it, [`News::follow`] goes.

use std::{
    collections::{BTreeMap, BTreeSet},
    mem,
    ops::{Deref, DerefMut},
    sync::{Arc, Mutex, MutexGuard},
    thread,
    time::Duration,
};

use kernoid_spaces::{SyncError, transport::Transport};
use serde::Deserialize;
use serde_json::{Map, Value, json};

use crate::{AppError, Sha256Hash, SpaceId, StreamId, Workspace};

/// What the addresses of originals at a relay have, and no others.
const ORIGINALS: &str = "/originals/";
/// How often an original is sealed again whose stream got a new key before it arrived.
const ATTEMPTS: usize = 3;
/// After so many passes of a synchronisation that had to ask, everything is asked for at once. Three do for what others
/// wrote; more are only needed when what they wrote leads to more again and again.
const PASSES: usize = 12;
/// How many records are taken in while the workspace is held once …
const STEP: usize = 50;
/// … or, for each of them, how many streams are looked at that have none: the engine reads their last record again.
const LOOKS: usize = 10;
/// Of a long stream more are taken at once, one for so many read before: for each time the engine reads all of those again.
/// The stream of a space has a record for each document.
const BEFORE: i64 = 25;
/// How long others have to get at the workspace before the next.
const TURN: Duration = Duration::from_millis(1);
/// How many bytes of answers are held before they are taken in. One answer has 64 MiB at most, and is always taken.
const HELD: usize = 64 * 1024 * 1024;

/// What the engine hears of a request that is noted.
const LATER: &str = "asked once the workspace is free";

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

impl Request {
    fn new(method: &str, url: &str, headers: &[(&str, &str)], body: Option<Vec<u8>>) -> Self {
        Request {
            method: method.to_owned(),
            url: url.to_owned(),
            headers: headers.iter().map(|(n, v)| ((*n).to_owned(), (*v).to_owned())).collect(),
            body,
        }
    }
}

/// What becomes of requests now: those about originals, or all of a synchronisation.
#[derive(Default)]
enum Now {
    /// They are sent, as all others.
    #[default]
    Sent,
    /// Those that fetch are answered from here, or noted.
    Fetching { answers: Answers, asked: Vec<Request> },
    /// Those that bring are noted, and taken for done.
    Bringing(Vec<Request>),
    /// A synchronisation: what it asks is answered from here, or noted.
    Reading(News),
}

/// A stream in a question what is new: what a stream had after a position, read with a key.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Deserialize)]
struct Asked {
    stream: String,
    after: i64,
    read: String,
}

/// What a synchronisation asked for, and what came back.
#[derive(Default)]
struct News {
    /// By the address asked: the roster, requests to join.
    answers: Answers,
    /// What the relay said of each stream, and to which question.
    streams: BTreeMap<String, (Asked, Value)>,
    /// Streams others wrote into since the synchronisation began: nothing is said of them until the next one.
    others: BTreeSet<String>,
    /// Up to where each stream was read before this pass.
    read: BTreeMap<String, i64>,
    /// What was handed over, by its question. Where nothing was new, that is done; records whose key did not come yet are
    /// met again with each pass.
    taken: BTreeSet<Asked>,
    /// What this pass took in, in streams looked at, and whether it left something.
    step: usize,
    left: bool,
    /// Streams of which the relay lost something, as the passes said.
    behind: BTreeSet<StreamId>,
    /// The answer to a question what is new that is none: the relay could not be reached, or refuses.
    failed: Option<Answer>,
    asked: Vec<Request>,
    /// Records were taken in: what is asked for from now on may follow from them.
    taking: bool,
    /// Everything is sent at once.
    direct: bool,
}

impl News {
    /// The answer to a request, if it is not to be sent now.
    fn answer(&mut self, method: &str, url: &str, headers: &[(&str, &str)], body: Option<&Vec<u8>>) -> Option<Answer> {
        if self.direct {
            return None;
        }
        match (method, body) {
            ("GET", None) if !self.taking && comes_first(url) => {
                if let Some(answer) = self.answers.get(url) {
                    return Some(answer.clone());
                }
                self.asked.push(Request::new(method, url, headers, None));
                Some(Err(LATER.into()))
            }
            ("POST", Some(body)) if follows(url) => self.follow(url, headers, body),
            ("GET", _) => None,
            _ => {
                self.wrote(url);
                None
            }
        }
    }

    /// What is new in streams: what is known of them, by steps. If something is not known, the page is to be asked.
    fn follow(&mut self, url: &str, headers: &[(&str, &str)], body: &[u8]) -> Option<Answer> {
        if let Some(failed) = &self.failed {
            return Some(failed.clone());
        }
        // Not asked as this knows it: sent as it is.
        let page: Vec<Asked> = serde_json::from_slice(body).ok()?;
        let mut said = Map::new();
        let mut unknown = false;
        for one in page {
            let Some(mut known) = self.known(&one) else {
                unknown |= !self.others.contains(&one.stream);
                continue;
            };
            let read = self.read.get(&one.stream).copied().unwrap_or(0);
            let new = records(&known).iter().filter(|record| position(record) > read).count();
            if self.taken.contains(&one) {
                if new == 0 {
                    continue;
                }
            } else {
                let room = (STEP * LOOKS).saturating_sub(self.step);
                if room < if new > 0 { LOOKS } else { 1 } {
                    self.left = true;
                    continue;
                }
                let most = (room / LOOKS).max(usize::try_from(read / BEFORE).unwrap_or(0));
                if new > most {
                    // The first of them, as the relay does when it has more than it says at once.
                    let first = records(&known).len() - new + most;
                    known = json!({ "records": &records(&known)[..first], "more": true });
                    self.left = true;
                }
                self.step += (new * LOOKS).max(1);
                self.taken.insert(one.clone());
            }
            said.insert(one.stream, known);
        }
        self.taking |= !said.is_empty();
        if unknown {
            self.asked.push(Request::new("POST", url, headers, Some(body.to_vec())));
        }
        Some(Ok((200, serde_json::to_vec(&json!({ "streams": said })).expect("JSON"))))
    }

    /// What the relay has of a stream after a position, if it said so.
    fn known(&self, one: &Asked) -> Option<Value> {
        let (asked, said) = self.streams.get(&one.stream).filter(|(asked, _)| asked.read == one.read)?;
        if one.after == asked.after {
            return Some(said.clone());
        }
        let after: Vec<&Value> = records(said).iter().filter(|record| position(record) > one.after).collect();
        // Asked from an earlier position it had more than it said: what comes after is not known.
        let known = one.after > asked.after && !(after.is_empty() && said["more"] == true);
        known.then(|| json!({ "records": after, "more": said["more"] == true }))
    }

    /// Something was sent to an address that writes.
    fn wrote(&mut self, url: &str) {
        match stream_in(url) {
            Some(stream) => drop(self.streams.remove(stream)),
            None if comes_first(url) => self.answers.retain(|asked, _| !same_path(asked, url)),
            None => {}
        }
    }

    /// Keeps the answer to a request.
    fn keep(&mut self, request: Request, answer: Answer) {
        let Some(body) = request.body else {
            self.answers.insert(request.url, answer);
            return;
        };
        let read = |answer: &Answer| {
            let (_, bytes) = answer.as_ref().ok().filter(|(status, _)| *status == 200)?;
            let Value::Object(mut answer) = serde_json::from_slice(bytes).ok()? else { return None };
            let Value::Object(streams) = answer.remove("streams")? else { return None };
            Some((serde_json::from_slice::<Vec<Asked>>(&body).ok()?, streams))
        };
        let Some((page, mut streams)) = read(&answer) else {
            self.failed = Some(answer);
            return;
        };
        for one in page {
            // Of one the relay says nothing of, that is what it said.
            let said = streams.remove(&one.stream).unwrap_or(Value::Null);
            self.streams.insert(one.stream.clone(), (one, said));
        }
    }
}

/// The records in what the relay says of a stream.
fn records(said: &Value) -> &[Value] {
    said["records"].as_array().map_or(&[], Vec::as_slice)
}

fn position(record: &Value) -> i64 {
    record["position"].as_i64().unwrap_or(0)
}

/// Whether an address is asked before anything is taken in: the roster, requests to join.
fn comes_first(url: &str) -> bool {
    let path = url.split('?').next().unwrap_or(url);
    path.ends_with("/roster") || path.ends_with("/requests")
}

/// Whether two addresses differ in their query at most.
fn same_path(one: &str, other: &str) -> bool {
    one.split('?').next() == other.split('?').next()
}

/// Whether an address tells what is new in streams.
fn follows(url: &str) -> bool {
    url.ends_with("/follow")
}

/// The stream an address is about, if it is about one.
fn stream_in(url: &str) -> Option<&str> {
    url.split_once("/streams/")?.1.split(['/', '?']).next()
}

/// The way of a server's workspace to its relay.
pub(crate) struct Courier {
    relay: Arc<dyn Transport>,
    now: Mutex<Now>,
    /// While a synchronisation goes on: where others sent something that writes, when it left the workspace to them.
    written: Mutex<Option<Vec<String>>>,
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
        Courier { relay, now: Mutex::default(), written: Mutex::default() }
    }

    fn now(&self) -> MutexGuard<'_, Now> {
        self.now.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn written(&self) -> MutexGuard<'_, Option<Vec<String>>> {
        self.written.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Whether what is missing is noted now, to be asked for later.
    pub(crate) fn is_fetching(&self) -> bool {
        matches!(*self.now(), Now::Fetching { .. })
    }

    fn deliver(&self, request: &Request) -> Answer {
        let headers: Vec<(&str, &str)> = request.headers.iter().map(|(n, v)| (n.as_str(), v.as_str())).collect();
        self.relay.send(&request.method, &request.url, &headers, request.body.clone())
    }
}

impl Transport for Courier {
    fn send(&self, method: &str, url: &str, headers: &[(&str, &str)], body: Option<Vec<u8>>) -> Answer {
        if url.contains(ORIGINALS) {
            let request = |body| Request::new(method, url, headers, body);
            match (&mut *self.now(), method) {
                (Now::Fetching { answers, asked }, "GET") => {
                    if let Some(answer) = answers.get(url) {
                        return answer.clone();
                    }
                    if !asked.iter().any(|other| other.url == url) {
                        asked.push(request(body));
                    }
                    return Err(LATER.into());
                }
                (Now::Bringing(noted), "PUT") => {
                    noted.push(request(body));
                    return Ok((201, Vec::new()));
                }
                _ => {}
            }
        } else if let Now::Reading(news) = &mut *self.now() {
            if let Some(answer) = news.answer(method, url, headers, body.as_ref()) {
                return answer;
            }
        } else if method != "GET"
            && !follows(url)
            && let Some(written) = &mut *self.written()
        {
            written.push(url.to_owned());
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
            let answer = courier.deliver(&request);
            known.insert(request.url, answer);
        }
    }
}

/// What a pass of a synchronisation left to do.
enum Pass {
    /// These are to be asked, if any, then it goes on.
    Ask(Vec<Request>),
    Done(Result<(), AppError>),
}

/// Synchronises a space with the workspace that `lock` gives. What is new is asked for while nobody holds it; it is held
/// to send what waits, and to take in what came. Whether something came.
pub(crate) fn synchronise<W: DerefMut<Target = Workspace>>(
    lock: impl Fn() -> W,
    space: &SpaceId,
) -> Result<bool, AppError> {
    let mut news = News::default();
    let mut received = false;
    let mut tries = 0;
    loop {
        let (courier, asked) = {
            let mut workspace = lock();
            let courier = workspace.wire.clone();
            for url in courier.written().replace(Vec::new()).unwrap_or_default() {
                news.wrote(&url);
                news.others.extend(stream_in(&url).map(str::to_owned));
            }
            // What waits is sent first, which may read on in between: all of it at once then.
            news.direct = tries >= PASSES || workspace.queued(space)? > 0;
            news.taking = false;
            (news.step, news.left) = (0, false);
            let (next, came) = workspace.pass(space, &mut news);
            received |= came;
            match next {
                Pass::Ask(asked) => (courier, asked),
                Pass::Done(done) => {
                    *courier.written() = None;
                    return done.map(|()| received);
                }
            }
        };
        tries += usize::from(!asked.is_empty());
        thread::sleep(TURN);
        let mut held = 0;
        for request in asked {
            // The rest is asked for once this is taken in.
            if held > HELD {
                break;
            }
            let answer = courier.deliver(&request);
            held += answer.as_ref().map_or(0, |(_, bytes)| bytes.len());
            news.keep(request, answer);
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
            let (status, answer) = courier.deliver(&request).map_err(SyncError::Unreachable)?;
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
    /// How much waits for the relay of a space.
    fn queued(&self, space: &SpaceId) -> Result<usize, AppError> {
        Ok(self.streams.queued(space)?)
    }

    /// A pass of a synchronisation with what is known; whether something came.
    fn pass(&mut self, space: &SpaceId, news: &mut News) -> (Pass, bool) {
        if let Err(error) = self.whole(space) {
            return (Pass::Done(Err(error)), false);
        }
        news.read = match self.streams.streams(space) {
            Ok(streams) => streams.into_iter().map(|state| (state.stream.to_string(), state.position)).collect(),
            Err(error) => return (Pass::Done(Err(error.into())), false),
        };
        let courier = self.wire.clone();
        *courier.now() = Now::Reading(mem::take(news));
        let until = Until(&courier);
        let report = self.streams.sync(space);
        if let Now::Reading(noted) = mem::take(&mut *courier.now()) {
            *news = noted;
        }
        drop(until);
        // Others go on with what came, also when more is to be asked for.
        let received = self.streams.store().has_changes(space);
        // What came is taken in before more is asked for: it may name streams that are to be asked for, too.
        let asked = mem::take(&mut news.asked).into_iter().filter(|_| !news.left).collect::<Vec<_>>();
        let report = match report {
            Err(SyncError::RelayBehind(streams)) if !streams.is_empty() => {
                news.behind.extend(streams);
                Err(SyncError::RelayBehind(news.behind.iter().cloned().collect()))
            }
            Ok(_) if !news.behind.is_empty() => Err(SyncError::RelayBehind(news.behind.iter().cloned().collect())),
            report => report,
        };
        // While records are taken in nothing is noted that the engine takes for an error: this one would come again.
        let failed = news.taking && report.as_ref().is_err_and(|error| !matches!(error, SyncError::RelayBehind(_)));
        if failed || (asked.is_empty() && !news.left) {
            let done = self.note_sync(space, report).map(drop);
            return (Pass::Done(done), received);
        }
        match self.refresh(space) {
            Ok(()) => (Pass::Ask(asked), received),
            Err(error) => (Pass::Done(Err(error)), received),
        }
    }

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

#[cfg(test)]
mod tests {
    use std::{
        collections::BTreeSet,
        panic::{AssertUnwindSafe, catch_unwind},
        path::Path,
        sync::{OnceLock, Weak},
    };

    use aktujo_core::CRYPT_DOMAIN;
    use kernoid_crypt::stream::Permission;
    use kernoid_spaces::{store::Store, transport::default_transport};

    use super::*;
    use crate::{Leaving, NewFile, tests::Scratch};

    type Work = Box<dyn FnMut(&str) + Send>;

    /// A way to the relay that notes whether the workspace was free at each request, and does something once one was
    /// answered.
    struct Watched {
        relay: Arc<dyn Transport>,
        workspace: OnceLock<Weak<Mutex<Workspace>>>,
        asked: Mutex<Vec<(String, bool)>>,
        after: Mutex<Option<Work>>,
        away: Mutex<bool>,
        /// It has no records any more.
        lost: Mutex<bool>,
    }

    impl Watched {
        fn after(&self, work: impl FnMut(&str) + Send + 'static) {
            *self.after.lock().unwrap() = Some(Box::new(work));
        }

        fn asked(&self) -> Vec<(String, bool)> {
            mem::take(&mut *self.asked.lock().unwrap())
        }
    }

    impl Transport for Watched {
        fn send(&self, method: &str, url: &str, headers: &[(&str, &str)], body: Option<Vec<u8>>) -> Answer {
            let free = self.workspace.get().and_then(Weak::upgrade).is_some_and(|w| w.try_lock().is_ok());
            let what = format!("{method} {}", url.split('?').next().unwrap().rsplit('/').next().unwrap());
            self.asked.lock().unwrap().push((what.clone(), free));
            if *self.away.lock().unwrap() {
                return Err("away".into());
            }
            let mut answer = self.relay.send(method, url, headers, body);
            if follows(url) && *self.lost.lock().unwrap() {
                let (status, said) = answer.unwrap();
                let mut said: Value = serde_json::from_slice(&said).unwrap();
                for (_, stream) in said["streams"].as_object_mut().unwrap() {
                    stream["records"] = json!([]);
                }
                answer = Ok((status, serde_json::to_vec(&said).unwrap()));
            }
            // Taken out, so that what it does may ask the relay as well.
            let work = self.after.lock().unwrap().take();
            if let Some(mut work) = work {
                work(&what);
                self.after.lock().unwrap().get_or_insert(work);
            }
            answer
        }
    }

    type Shared = Arc<Mutex<Workspace>>;

    fn server(name: &str, store: Store) -> (Shared, Arc<Watched>) {
        let way = Arc::new(Watched {
            relay: default_transport(),
            workspace: OnceLock::new(),
            asked: Mutex::default(),
            after: Mutex::default(),
            away: Mutex::default(),
            lost: Mutex::default(),
        });
        let workspace = Workspace::on_server(Box::new(store), way.clone(), name).unwrap();
        let workspace = Arc::new(Mutex::new(workspace));
        way.workspace.set(Arc::downgrade(&workspace)).unwrap();
        (workspace, way)
    }

    fn held(workspace: &Shared) -> MutexGuard<'_, Workspace> {
        workspace.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn sync(workspace: &Shared, space: &SpaceId) -> Result<bool, AppError> {
        synchronise(|| held(workspace), space)
    }

    fn add(workspace: &Shared, space: &SpaceId, text: &str) {
        let file = NewFile { name: text, media_type: "text/plain", bytes: text.as_bytes() };
        held(workspace).add_document(space, file).unwrap();
    }

    fn rename(workspace: &Shared, space: &SpaceId, from: &str, to: &str) {
        let mut workspace = held(workspace);
        let id = workspace.documents(space).unwrap().iter().find(|d| d.title == from).unwrap().id.clone();
        workspace.set_title(space, &id, to).unwrap();
    }

    fn titles(workspace: &Shared, space: &SpaceId) -> BTreeSet<String> {
        held(workspace).documents(space).unwrap().iter().map(|d| d.title.clone()).collect()
    }

    fn set(titles: &[&str]) -> BTreeSet<String> {
        titles.iter().map(|title| (*title).to_owned()).collect()
    }

    struct Two {
        first: Shared,
        second: Shared,
        way: Arc<Watched>,
        space: SpaceId,
    }

    /// Two servers of one space with documents shown to all in it; `way` is the second's.
    fn two(store: Store, another_person: bool) -> Two {
        let relay = kernoid_relay::testing::start(CRYPT_DOMAIN.scheme);
        let (first, _) = server("first", Store::in_memory().unwrap());
        let (second, way) = server("second", store);
        let space = held(&first).found_at("Papers", &relay).unwrap();
        for text in ["one", "two", "three"] {
            add(&first, &space, text);
        }
        let invitation = held(&first).invite(&space, another_person, &[Permission::Write]).unwrap();
        held(&second).join(&invitation, Some("Second")).unwrap();
        sync(&first, &space).unwrap();
        assert!(sync(&second, &space).unwrap());
        assert_eq!(titles(&second, &space), set(&["one", "two", "three"]));
        assert!(!sync(&second, &space).unwrap(), "nothing is new");
        way.asked();
        Two { first, second, way, space }
    }

    #[test]
    fn nobody_waits_for_the_relay() {
        let Two { first, second, way, space } = two(Store::in_memory().unwrap(), false);
        for n in 0..3 * STEP {
            rename(&first, &space, &if n == 0 { "one".into() } else { format!("uno {n}") }, &format!("uno {}", n + 1));
        }
        rename(&first, &space, &format!("uno {}", 3 * STEP), "uno");
        assert!(sync(&second, &space).unwrap());
        assert_eq!(titles(&second, &space), set(&["uno", "two", "three"]));
        let asked = way.asked();
        let what: Vec<&str> = asked.iter().map(|(what, _)| what.as_str()).collect();
        assert_eq!(what, ["GET roster", "POST follow"]);
        assert!(asked.iter().all(|(_, free)| *free), "{asked:?}");

        // Documents of both, added at once.
        add(&first, &space, "from the first");
        add(&second, &space, "from the second");
        sync(&first, &space).unwrap();
        sync(&second, &space).unwrap();
        assert_eq!(titles(&second, &space).len(), 5);
        assert_eq!(titles(&first, &space), titles(&second, &space));

        *way.away.lock().unwrap() = true;
        assert!(sync(&second, &space).is_err());
        let synced = held(&second).spaces().unwrap()[0].synced.clone().unwrap();
        assert!(synced.problem.unwrap().contains("away"));
        *way.away.lock().unwrap() = false;
        assert!(!sync(&second, &space).unwrap());
    }

    #[test]
    fn a_connection_lost_while_taking_in_ends_it() {
        let Two { first, second, way, space } = two(Store::in_memory().unwrap(), false);
        // More than a step.
        for n in 0..STEP + 5 {
            add(&first, &space, &format!("new {n}"));
        }
        let gone = Arc::downgrade(&way);
        way.after(move |what| {
            if what == "POST follow" {
                *gone.upgrade().unwrap().away.lock().unwrap() = true;
            }
        });
        assert!(sync(&second, &space).is_err());
        let asked = way.asked();
        let what: Vec<&str> = asked.iter().map(|(what, _)| what.as_str()).collect();
        assert_eq!(what, ["GET roster", "POST follow", "GET records"], "not tried again and again");
        *way.after.lock().unwrap() = None;
        *way.away.lock().unwrap() = false;
        assert!(sync(&second, &space).unwrap());
        assert_eq!(titles(&first, &space), titles(&second, &space));
        let asked = way.asked();
        assert_eq!(asked.iter().filter(|(what, _)| what == "POST follow").count(), 2, "{asked:?}");
    }

    #[test]
    fn a_relay_that_lost_something_is_told_of() {
        let Two { first, second, way, space } = two(Store::in_memory().unwrap(), false);
        *way.lost.lock().unwrap() = true;
        rename(&first, &space, "one", "uno");
        for _ in 0..2 {
            let error = sync(&second, &space).unwrap_err();
            assert!(matches!(error, AppError::Sync(SyncError::RelayBehind(streams)) if streams.len() >= 3));
        }
        *way.lost.lock().unwrap() = false;
        assert!(sync(&second, &space).unwrap());
    }

    /// After each request of a synchronisation both write into what it asks for, and into new documents: nothing is lost,
    /// and the relay is not said to have lost anything.
    #[test]
    fn what_is_written_meanwhile_is_not_lost() {
        let Two { first, second, way, space } = two(Store::in_memory().unwrap(), false);
        let (theirs, ours, of) = (first.clone(), Arc::downgrade(&second), space.clone());
        let id = held(&first).documents(&space).unwrap()[0].id.clone();
        let mut n = 0;
        way.after(move |_| {
            // Only when the workspace is free, as nobody else could write otherwise.
            let Some(ours) = ours.upgrade() else { return };
            if n == 6 || ours.try_lock().is_err() {
                return;
            }
            n += 1;
            held(&theirs).set_title(&of, &id, &format!("theirs {n}")).unwrap();
            held(&ours).set_title(&of, &id, &format!("ours {n}")).unwrap();
            add(&theirs, &of, &format!("their document {n}"));
            add(&ours, &of, &format!("our document {n}"));
        });
        for _ in 0..4 {
            sync(&second, &space).unwrap();
        }
        *way.after.lock().unwrap() = None;
        for workspace in [&second, &first] {
            sync(workspace, &space).unwrap();
        }
        assert_eq!(titles(&first, &space), titles(&second, &space));
        assert_eq!(titles(&first, &space).len(), 3 + 2 * 6);
        let history = |workspace: &Shared| {
            let workspace = held(workspace);
            let log = workspace.space_log(&space).unwrap();
            log.ordered().iter().map(|(hash, _)| hash.to_string()).collect::<Vec<_>>()
        };
        assert_eq!(history(&first), history(&second));
    }

    /// The program ends at any request of a synchronisation, before or after the relay answered: what the next one takes
    /// in is everything.
    #[test]
    fn a_synchronisation_that_broke_off_is_made_good() {
        let scratch = Scratch::new("broke-off");
        std::fs::create_dir_all(&scratch.0).unwrap();
        let open = |database: &Path| Store::open(database).unwrap();
        let database = scratch.0.join("node.sqlite");
        let Two { first, second, way, space } = two(open(&database), false);
        drop((second, way));
        let mut expected = set(&["one", "two", "three"]);
        for at in 0.. {
            rename(&first, &space, &expected.pop_first().unwrap(), &format!("renamed {at}"));
            add(&first, &space, &format!("added {at}"));
            expected.extend([format!("renamed {at}"), format!("added {at}")]);

            let (second, way) = server("second", open(&database));
            let mut n = 0;
            way.after(move |_| {
                n += 1;
                assert!(n <= at, "the program ends");
            });
            let ended = catch_unwind(AssertUnwindSafe(|| sync(&second, &space).unwrap())).is_err();
            drop((second, way));

            let (second, way) = server("second", open(&database));
            sync(&second, &space).unwrap();
            assert_eq!(titles(&second, &space), expected, "ended at request {at}");
            drop((second, way));
            if !ended {
                assert!(at >= 2, "{at}");
                break;
            }
        }
    }

    /// Somebody is removed while they synchronise: what is written after that does not reach them, whichever answers they
    /// had already.
    #[test]
    fn who_is_removed_meanwhile_gets_nothing_written_after() {
        for at in ["GET roster", "POST follow"] {
            let Two { first, second, way, space } = two(Store::in_memory().unwrap(), true);
            let (theirs, of) = (first.clone(), space.clone());
            let mut done = false;
            way.after(move |what| {
                if what == at && !done {
                    done = true;
                    held(&theirs).remove_member(&of, "Second", Leaving::ToSpace).unwrap();
                    rename(&theirs, &of, "one", "secret");
                    add(&theirs, &of, "another secret");
                }
            });
            let _ = sync(&second, &space);
            assert!(sync(&second, &space).is_err(), "removed");
            assert!(titles(&second, &space).iter().all(|title| !title.contains("secret")), "{at}");
            sync(&first, &space).unwrap();
            assert!(titles(&first, &space).contains("secret"));
        }
    }

    /// Who may write no longer is refused as soon as a synchronisation brought that, also before it is over.
    #[test]
    fn a_right_taken_away_holds_once_it_came() {
        let Two { first, second, way, space } = two(Store::in_memory().unwrap(), true);
        let person = held(&second).me(&space).unwrap();
        held(&first).give_role(&space, &person, crate::GUEST).unwrap();
        assert!(sync(&second, &space).unwrap());
        let free = way.asked().iter().all(|(_, free)| *free);
        assert!(free);
        let file = NewFile { name: "a", media_type: "text/plain", bytes: b"more" };
        assert!(matches!(held(&second).add_document(&space, file), Err(AppError::NotAllowed(_))));
    }

    fn follow(news: &mut News, streams: &[(&str, i64)]) -> Value {
        let page: Vec<Value> =
            streams.iter().map(|(stream, after)| json!({"stream": stream, "after": after, "read": "key"})).collect();
        let body = serde_json::to_vec(&page).unwrap();
        let (status, answer) =
            news.answer("POST", "http://relay/v2/spaces/s/follow", &[], Some(&body)).unwrap().unwrap();
        assert_eq!(status, 200);
        serde_json::from_slice::<Value>(&answer).unwrap()["streams"].clone()
    }

    /// Many records are taken in by steps, of a stream with more than that the first – once, as those of some cannot be read yet.
    #[test]
    fn a_pass_takes_in_a_step() {
        let mut news = News::default();
        let names: Vec<String> = (0..5).map(|n| format!("s{n}")).collect();
        let page: Vec<(&str, i64)> = names.iter().map(|name| (name.as_str(), 0)).collect();
        follow(&mut news, &page);
        let many: Vec<Value> = (1..=STEP * 2 / 5).map(|position| json!({ "position": position })).collect();
        let said: Map<String, Value> = names.iter().map(|name| (name.clone(), json!({ "records": many }))).collect();
        let request = news.asked.pop().unwrap();
        news.keep(request, Ok((200, serde_json::to_vec(&json!({ "streams": said })).unwrap())));
        // The first is read already, the others are not, whatever happens.
        news.read.insert("s0".into(), 1_000);
        let mut given = Vec::new();
        for _ in 0..3 {
            (news.step, news.left) = (0, false);
            given.push((follow(&mut news, &page).as_object().unwrap().len(), news.left));
        }
        assert_eq!(given, [(4, true), (4, false), (4, false)], "what has nothing new is handed over once");
        // Asked from where one of them, of which a part was said, was read.
        news.read.insert("s3".into(), 10);
        (news.step, news.left) = (0, false);
        let rest = follow(&mut news, &[("s3", 10)]);
        assert_eq!(records(&rest["s3"]).len(), STEP * 2 / 5 - 10);

        // Those that have nothing new are looked at by steps as well.
        let mut news = News::default();
        let names: Vec<String> = (0..STEP * LOOKS + 7).map(|n| format!("s{n}")).collect();
        let page: Vec<(&str, i64)> = names.iter().map(|name| (name.as_str(), 0)).collect();
        follow(&mut news, &page);
        let request = news.asked.pop().unwrap();
        news.keep(request, Ok((200, br#"{"streams": {}}"#.to_vec())));
        for (handed, left) in [(STEP * LOOKS, true), (7, false), (0, false)] {
            (news.step, news.left) = (0, false);
            assert_eq!((follow(&mut news, &page).as_object().unwrap().len(), news.left), (handed, left));
        }
        assert!(news.asked.is_empty());
    }

    #[test]
    fn what_is_not_known_is_asked_for() {
        let mut news = News::default();
        let roster = "http://relay/v2/spaces/s/roster?after=3";
        assert!(news.answer("GET", roster, &[], None).unwrap().is_err());
        assert_eq!(follow(&mut news, &[("a", 1), ("b", 2)]), json!({}));
        assert_eq!(follow(&mut news, &[("c", 1)]), json!({}));
        let asked = mem::take(&mut news.asked);
        assert_eq!(asked.len(), 3, "all pages in one pass");
        for (request, said) in asked.into_iter().zip([
            json!([]),
            json!({"streams": {"a": {"records": [{"position": 2}]}}}),
            json!({"streams": {"c": {"records": [{"position": 2}, {"position": 3}]}}}),
        ]) {
            news.keep(request, Ok((200, serde_json::to_vec(&said).unwrap())));
        }
        assert!(news.answer("GET", roster, &[], None).unwrap().is_ok());
        assert_eq!(follow(&mut news, &[("a", 1), ("b", 2)]), json!({"a": {"records": [{"position": 2}]}, "b": null}));
        assert!(news.answer("GET", roster, &[], None).is_none(), "what follows from records is asked for at once");

        // From a later position on, it is known as well; from an earlier one, or with another key, it is not.
        let rest = json!({"c": {"records": [{"position": 3}], "more": false}});
        assert_eq!(follow(&mut news, &[("c", 2)]), rest);
        assert_eq!(follow(&mut news, &[("a", 0), ("c", 1)])["a"], Value::Null);
        assert_eq!(mem::take(&mut news.asked).len(), 1);
        news.taking = false;

        // Written into by others: nothing is said of it this time. By the synchronisation itself: asked for again.
        news.wrote("http://relay/v2/spaces/s/streams/a/records");
        news.others.insert("a".into());
        assert_eq!(
            follow(&mut news, &[("a", 1), ("c", 1)]),
            json!({"c": {"records": [{"position": 2}, {"position": 3}]}})
        );
        assert!(news.answer("POST", "http://relay/v2/spaces/s/streams/c/records", &[], Some(&Vec::new())).is_none());
        assert_eq!(follow(&mut news, &[("c", 1)]), json!({}));

        // Where it had more than it said, only what it said is known.
        let more = json!({"streams": {"d": {"records": [{"position": 5}], "more": true}}});
        assert_eq!(follow(&mut news, &[("d", 4)]), json!({}));
        let request = news.asked.pop().unwrap();
        news.keep(request, Ok((200, serde_json::to_vec(&more).unwrap())));
        assert_eq!(follow(&mut news, &[("d", 4)]), more["streams"]);
        assert_eq!(follow(&mut news, &[("d", 5)]), json!({}));

        news.taking = false;
        news.wrote("http://relay/v2/spaces/s/requests");
        assert!(news.answer("GET", roster, &[], None).unwrap().is_ok());
        news.wrote("http://relay/v2/spaces/s/roster");
        assert!(news.answer("GET", roster, &[], None).unwrap().is_err(), "another roster since");
    }
}
