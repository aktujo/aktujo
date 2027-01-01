// SPDX-License-Identifier: MIT
//! A server whose relay keeps the originals where nobody answers for a while: only who needs one waits.

use std::{
    ops::Range,
    sync::{Arc, Condvar, Mutex, MutexGuard},
    thread,
    time::Duration,
};

use aktujo_service::{
    Adding, CRYPT_DOMAIN, DocumentId, LinkTerms, NewFile, Original, Pass, ReadState, Reader, Search, SpaceId,
    SpaceRules, Syncer, Target, Worker, Workspace, add_document_with, add_version_with, fetching, read_all,
};
use kernoid_spaces::{
    store::Store,
    transport::{Transport, default_transport},
};

/// The way to a relay on which requests for originals stop while it is shut.
struct Way {
    relay: Arc<dyn Transport>,
    state: Mutex<State>,
    changed: Condvar,
}

#[derive(Default)]
struct State {
    shut: bool,
    refused: bool,
    /// The relay is out of reach altogether.
    left: bool,
    waiting: usize,
    fetched: usize,
}

impl Way {
    fn new() -> Arc<Way> {
        Arc::new(Way { relay: default_transport(), state: Mutex::default(), changed: Condvar::new() })
    }

    fn shut(&self, shut: bool) {
        self.state.lock().unwrap().shut = shut;
        self.changed.notify_all();
    }

    fn refuse(&self, refused: bool) {
        self.state.lock().unwrap().refused = refused;
    }

    fn leave(&self, left: bool) {
        self.state.lock().unwrap().left = left;
    }

    /// How many originals, or parts of them, were asked for since the last time.
    fn fetched(&self) -> usize {
        std::mem::take(&mut self.state.lock().unwrap().fetched)
    }

    /// Waits until `count` requests stand at the shut way.
    fn stopped(&self, count: usize) {
        let state = self.state.lock().unwrap();
        let wait = Duration::from_secs(20);
        let (state, _) = self.changed.wait_timeout_while(state, wait, |state| state.waiting < count).unwrap();
        assert_eq!(state.waiting, count);
    }
}

impl Transport for Way {
    fn send(
        &self,
        method: &str,
        url: &str,
        headers: &[(&str, &str)],
        body: Option<Vec<u8>>,
    ) -> Result<(u16, Vec<u8>), String> {
        if self.state.lock().unwrap().left {
            return Err("out of reach".into());
        }
        if url.contains("/originals/") {
            let mut state = self.state.lock().unwrap();
            if state.refused {
                return Ok((503, br#"{"error":"away"}"#.to_vec()));
            }
            state.fetched += usize::from(method == "GET");
            state.waiting += 1;
            self.changed.notify_all();
            let mut state = self.changed.wait_while(state, |state| state.shut).unwrap();
            state.waiting -= 1;
        }
        self.relay.send(method, url, headers, body)
    }
}

struct Server {
    workspace: Arc<Mutex<Workspace>>,
    space: SpaceId,
    way: Arc<Way>,
}

fn server() -> Server {
    let way = Way::new();
    let store = Box::new(Store::in_memory().unwrap());
    let mut workspace = Workspace::on_server(store, way.clone(), "server").unwrap();
    let space = workspace.found_at("School", &kernoid_relay::testing::start(CRYPT_DOMAIN.scheme)).unwrap();
    Server { workspace: Arc::new(Mutex::new(workspace)), space, way }
}

impl Server {
    /// The workspace, which is free: nobody waits while holding it.
    fn free(&self) -> MutexGuard<'_, Workspace> {
        self.workspace.try_lock().expect("nobody holds the workspace while waiting for the relay")
    }

    fn lock(&self) -> MutexGuard<'_, Workspace> {
        self.workspace.lock().unwrap()
    }

    fn add(&self, name: &str, bytes: &[u8]) -> DocumentId {
        add_document_with(|| self.lock(), &self.space, pdf(name, bytes), Adding::default()).unwrap().document
    }

    fn found(&self, words: &str) -> usize {
        self.lock().search(&Search { words: words.into(), ..Search::default() }).unwrap().len()
    }
}

fn pdf<'a>(name: &'a str, bytes: &'a [u8]) -> NewFile<'a> {
    NewFile { name, media_type: "application/pdf", bytes }
}

/// A PDF of one page that says `line`.
fn page(line: &str) -> Vec<u8> {
    let content = format!("BT /F1 18 Tf 72 720 Td ({line}) Tj ET");
    let objects = [
        "<< /Type /Catalog /Pages 2 0 R >>".to_owned(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_owned(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R /Resources << /Font << /F1 5 0 R >> >> >>"
            .to_owned(),
        format!("<< /Length {} >>\nstream\n{content}\nendstream", content.len()),
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>".to_owned(),
    ];
    let mut out = b"%PDF-1.7\n".to_vec();
    let mut offsets = Vec::new();
    for (i, object) in objects.iter().enumerate() {
        offsets.push(out.len());
        out.extend(format!("{} 0 obj\n{object}\nendobj\n", i + 1).bytes());
    }
    let xref = out.len();
    out.extend(format!("xref\n0 {}\n0000000000 65535 f \n", objects.len() + 1).bytes());
    for offset in offsets {
        out.extend(format!("{offset:010} 00000 n \n").bytes());
    }
    let end = format!("trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n", objects.len() + 1);
    out.extend(end.bytes());
    out
}

#[test]
fn nobody_waits_for_a_file_of_somebody_else() {
    let server = server();
    let space = &server.space;
    // Of two parts.
    let large: Vec<u8> = (0..17 * 1024 * 1024_u32).map(|i| (i % 251) as u8).collect();
    let first = server.add("first.pdf", &large);

    let hash = server.lock().document(space, &first).unwrap().current().original.hash;
    server.way.shut(true);
    thread::scope(|scope| {
        let fetched = scope.spawn(|| fetching(|| server.lock(), |w| w.original(&hash)));
        let added = scope.spawn(|| server.add("second.pdf", b"%PDF second"));
        let same = scope.spawn(|| server.add("again.pdf", b"%PDF second"));
        let newer =
            scope.spawn(|| add_version_with(|| server.lock(), space, &first, pdf("newer.pdf", b"%PDF newer")).unwrap());
        server.way.stopped(4);

        // Everyone else goes on: reading, writing, synchronising.
        server.free().set_title(space, &first, "The first").unwrap();
        assert_eq!(server.free().search(&Search::default()).unwrap().len(), 1, "what is on its way is not there yet");
        server.free().sync(space).unwrap();

        server.way.shut(false);
        assert!(fetched.join().unwrap().unwrap() == large, "both parts, in their order");
        let (added, same) = (added.join().unwrap(), same.join().unwrap());
        assert_eq!(added, same, "the same file at once is one document");
        newer.join().unwrap();
    });
    let workspace = server.lock();
    assert_eq!(workspace.search(&Search::default()).unwrap().len(), 2);
    let document = workspace.document(space, &first).unwrap();
    assert_eq!((document.title.as_str(), document.versions.len()), ("The first", 2));
}

#[test]
fn only_the_parts_asked_for_are_fetched() {
    let server = server();
    const PART: u64 = 16 * 1024 * 1024;
    // Every part differs from the others.
    let size = 2 * PART + 5;
    let recording: Vec<u8> = (0..size).map(|n| (n % 251) as u8).collect();
    let document = server.add("recording.pdf", &recording);
    let original = server.lock().document(&server.space, &document).unwrap().current().original.clone();
    let read = |original: &Original, range: Range<u64>| {
        server.way.fetched();
        let bytes = fetching(|| server.lock(), |w| w.original_range(original, range.clone())).unwrap();
        (bytes, server.way.fetched())
    };
    let bytes = |range: Range<u64>| &recording[range.start as usize..range.end as usize];
    for (range, parts) in [
        (0..1, 1),
        (PART - 1..PART, 1),
        (PART..PART + 1, 1),
        (PART - 2..PART + 2, 2),
        (2 * PART - 1..size, 2),
        (2 * PART..size, 1),
        (7..size, 3),
    ] {
        let (found, fetched) = read(&original, range.clone());
        assert!(found == bytes(range.clone()), "{range:?}");
        assert_eq!(fetched, parts, "{range:?}");
    }
    // Cut where it ends.
    assert!(read(&original, size - 2..size + 9).0 == bytes(size - 2..size));
    assert!(read(&original, size..size + 9).0.is_empty() && read(&original, 5..5).0.is_empty());
    // Whoever added it may have said another size: what is there counts.
    for said in [size - 1, size + 1, 3, 9 * PART] {
        let wrong = Original { size: said, ..original.clone() };
        assert!(read(&wrong, size - 2..size + 9).0 == bytes(size - 2..size), "{said}");
    }
}

#[test]
fn a_file_that_cannot_be_kept_is_no_document() {
    let server = server();
    server.way.refuse(true);
    let lock = || server.lock();
    let file = pdf("lost.pdf", b"%PDF lost");
    let error = add_document_with(lock, &server.space, file, Adding::default()).unwrap_err();
    assert!(error.to_string().contains("away"), "{error}");
    assert_eq!(server.found(""), 0);
    server.way.refuse(false);
    assert!(add_document_with(lock, &server.space, file, Adding::default()).unwrap().new);
}

#[test]
fn what_is_read_is_found_and_its_text_fetched_on_the_side() {
    let server = server();
    let space = &server.space;
    let lease = server.add("lease.pdf", &page("Rental agreement for the harbour flat"));
    let reader = Arc::new(Reader::text_layer());

    // Reading waits for the file, nobody else does.
    server.way.shut(true);
    thread::scope(|scope| {
        let read = scope.spawn(|| read_all(&server.workspace, &reader).unwrap());
        server.way.stopped(1);
        assert_eq!(server.free().read_state(space, &lease).unwrap(), ReadState::Waiting);
        server.way.shut(false);
        assert_eq!(read.join().unwrap(), 1);
    });
    assert_eq!(server.found("harbour"), 1);

    // A link to what it is now: the guest's page needs the snapshot, and the file.
    let target = Target::Document(lease.clone());
    let link = server
        .lock()
        .make_link(
            space,
            &target,
            LinkTerms { exactly_this: true, download: true, ..LinkTerms::default() },
            &SpaceRules::none(),
        )
        .unwrap()
        .link;
    let seen =
        fetching(|| server.lock(), |w| w.guest_file(&link.id, &link.secret, Pass::None, 0, 0, &SpaceRules::none()))
            .unwrap();
    assert_eq!(seen.0.name, "lease.pdf");

    // Without the relay's storage a change still goes, and what was found is found.
    server.way.refuse(true);
    server.free().set_title(space, &lease, "Harbour").unwrap();
    assert_eq!(server.found("agreement"), 1);
}

#[test]
fn a_server_that_starts_does_not_wait_for_texts() {
    let relay = kernoid_relay::testing::start(CRYPT_DOMAIN.scheme);
    let folder = std::env::temp_dir().join(format!("aktujo-away-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&folder);
    std::fs::create_dir_all(&folder).unwrap();
    let database = folder.join("node.sqlite");
    let way = Way::new();
    let open = || {
        let store = Box::new(Store::open(&database).unwrap());
        Arc::new(Mutex::new(Workspace::on_server(store, way.clone(), "server").unwrap()))
    };
    let reader = Arc::new(Reader::text_layer());
    {
        let workspace = open();
        let space = workspace.lock().unwrap().found_at("School", &relay).unwrap();
        workspace.lock().unwrap().add_document(&space, pdf("a.pdf", &page("a lighthouse"))).unwrap();
        read_all(&workspace, &reader).unwrap();
    }

    way.shut(true);
    let workspace = open();
    let found = |words: &str| {
        workspace.lock().unwrap().search(&Search { words: words.into(), ..Search::default() }).unwrap().len()
    };
    let worker = Arc::new(Worker::start(workspace.clone(), reader));
    way.stopped(1);
    assert_eq!((found(""), found("lighthouse")), (1, 0), "there, but for its text");
    way.shut(false);
    let syncer = Syncer::start(workspace.clone(), Some(worker), Duration::from_secs(3600));
    for _ in 0..200 {
        if found("lighthouse") == 1 {
            break;
        }
        thread::sleep(Duration::from_millis(50));
    }
    assert_eq!(found("lighthouse"), 1, "once the text is there");
    // Windows removes no database that is open.
    drop(syncer);
    drop(workspace);
    std::fs::remove_dir_all(&folder).unwrap();
}

#[test]
fn a_change_that_was_sent_is_not_followed_by_a_synchronisation() {
    let server = server();
    let one = server.add("one.pdf", b"%PDF one");
    let syncer = Syncer::start(server.workspace.clone(), None, Duration::from_secs(3600));
    let synced = || server.lock().spaces().unwrap()[0].synced.as_ref().map(|synced| synced.at);
    let until = |done: &dyn Fn() -> bool| {
        for _ in 0..400 {
            if done() {
                return true;
            }
            thread::sleep(Duration::from_millis(5));
        }
        false
    };
    let before = synced();
    assert!(until(&|| synced() != before), "the first round is there at once");
    let at = synced();

    server.lock().set_title(&server.space, &one, "changed").unwrap();
    assert_eq!(server.lock().spaces().unwrap()[0].queued, 0, "it was sent with the change");
    syncer.written();
    thread::sleep(Duration::from_millis(300));
    assert_eq!(synced(), at);

    // What could not be sent is, once the relay is there again.
    server.way.leave(true);
    server.lock().set_title(&server.space, &one, "changed again").unwrap();
    assert!(server.lock().spaces().unwrap()[0].queued > 0);
    server.way.leave(false);
    syncer.written();
    assert!(until(&|| server.lock().spaces().unwrap()[0].queued == 0));
    let at = synced();
    thread::sleep(Duration::from_millis(5));
    syncer.wake();
    assert!(until(&|| synced() != at), "asked for all, it asks for all");
}
