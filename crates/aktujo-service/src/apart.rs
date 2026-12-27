// SPDX-License-Identifier: MIT
//! Files are read and drawn in a process of their own, with limits. Whoever may add a document can bring one that was
//! made to take all memory or to be drawn without end; neither can be stopped from within. So a program that calls
//! [`work_apart`] first in its `main` starts itself once more for each file: that process has nothing but the file,
//! may take [`MEMORY`] and only so long for a page ([`Limits`]) – if it takes more, it ends, and the document is one that
//! could not be read.
//!
//! What is asked goes through its standard input – the request as JSON and the files, each after its length – and the
//! answer through its standard output: a byte [`PAGE`] after each page, then [`DONE`] or [`REFUSED`] with the answer or
//! the reason up to the end.

use std::{
    collections::VecDeque,
    env, io,
    io::{Read, Write},
    process::{Child, Command, Stdio},
    sync::{Condvar, Mutex, MutexGuard, OnceLock, mpsc},
    thread,
    time::{Duration, Instant},
};

use kernoid_core::Sha256Hash;
use serde::{Deserialize, Serialize};

use crate::AppError;

/// The argument that makes the program one that works on a file for itself.
const ARGUMENT: &str = "--work-apart";
/// The memory such a process may take. A sheet of A0 scanned at 600 dpi takes about 600 MB.
#[cfg(unix)]
const MEMORY: u64 = 2 << 30;
/// How long a file may take.
#[derive(Clone, Copy)]
struct Limits {
    page: Duration,
    in_all: Duration,
}

/// To read: a large sheet or a scan of many pages takes its time on a slow machine that is busy.
const READING: Limits = Limits { page: Duration::from_secs(300), in_all: Duration::from_secs(3600) };
/// To draw: somebody waits for it.
#[cfg(feature = "scan")]
const DRAWING: Limits = Limits { page: Duration::from_secs(60), in_all: Duration::from_secs(600) };
/// The longest answer: a document of pictures.
const ANSWER: u64 = 1 << 30;
/// How long a request that was not finished is refused at once.
const REMEMBERED: Duration = Duration::from_secs(600);
/// How many of them are remembered.
const FAILURES: usize = 256;

const PAGE: u8 = 0;
const DONE: u8 = 1;
const REFUSED: u8 = 2;

/// Set in a program that works apart.
static APART: OnceLock<()> = OnceLock::new();

/// Lets this program read and draw files in a process of its own: the program itself, started again. **The first thing
/// in `main`**, before arguments are read or anything is opened – started for a file, it does not return.
///
/// Without it files are worked on where the program runs, and one made for it can take the program down. That is what
/// remains where no program can be started, as on iOS, or where the program is not one's own, as in an app of Flutter.
///
/// ```no_run
/// aktujo_service::work_apart();
/// // … the program
/// ```
pub fn work_apart() {
    if env::args_os().nth(1).is_some_and(|argument| argument == ARGUMENT) {
        limit();
        // Not through a return from `main`: what the program does there is not for this process.
        std::process::exit(if answer().is_ok() { 0 } else { 1 });
    }
    let _ = APART.set(());
}

/// Whether files are worked on in a process of their own ([`work_apart`]).
pub fn works_apart() -> bool {
    APART.get().is_some()
}

/// What is asked for.
#[derive(Debug, Serialize, Deserialize)]
pub(crate) enum Request {
    /// The text of a file, with OCR or without.
    Read { media_type: String, ocr: bool },
    /// Something of `improving`.
    #[cfg(feature = "scan")]
    Scan(crate::improving::Asked),
}

impl Request {
    fn answer(self, files: &[Vec<u8>], page: impl FnMut()) -> Result<Vec<u8>, String> {
        match self {
            Request::Read { media_type, ocr } => crate::reading::answer(&files[0], &media_type, ocr, page),
            #[cfg(feature = "scan")]
            Request::Scan(asked) => asked.answer(files, page).map_err(|e| e.to_string()),
        }
    }

    /// Where it has to wait for its turn, how long it does, and what the work may take.
    fn terms(&self) -> (&'static Slots, Option<Duration>, Limits) {
        static READ: Slots = Slots::new();
        #[cfg(feature = "scan")]
        static DRAWN: Slots = Slots::new();
        match self {
            Request::Read { .. } => (&READ, None, READING),
            #[cfg(feature = "scan")]
            Request::Scan(_) => (&DRAWN, Some(DRAWING.page), DRAWING),
        }
    }
}

/// Why there is no answer.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Failed {
    /// The file cannot be read, or was not finished within the limits. Asked again, the answer is the same.
    File(String),
    /// This time no process could be started, or too many run already.
    Now(String),
}

impl From<Failed> for AppError {
    fn from(failed: Failed) -> Self {
        match failed {
            Failed::File(why) => AppError::Scan(why),
            Failed::Now(why) => AppError::Busy(why),
        }
    }
}

/// How many processes run at once, so that their memory together has a limit too.
struct Slots {
    taken: Mutex<usize>,
    free: Condvar,
}

struct Slot<'a>(&'a Slots);

impl Slots {
    const fn new() -> Self {
        Slots { taken: Mutex::new(0), free: Condvar::new() }
    }

    fn take(&self, patience: Option<Duration>) -> Option<Slot<'_>> {
        let most = thread::available_parallelism().map_or(1, |n| n.get() / 2).clamp(1, 4);
        let full = |taken: &mut usize| *taken >= most;
        let taken = locked(&self.taken);
        let mut taken = match patience {
            None => self.free.wait_while(taken, full).unwrap_or_else(|poisoned| poisoned.into_inner()),
            Some(patience) => {
                let waited = self.free.wait_timeout_while(taken, patience, full);
                let (taken, waited) = waited.unwrap_or_else(|poisoned| poisoned.into_inner());
                if waited.timed_out() {
                    return None;
                }
                taken
            }
        };
        *taken += 1;
        Some(Slot(self))
    }
}

impl Drop for Slot<'_> {
    fn drop(&mut self) {
        *locked(&self.0.taken) -= 1;
        self.0.free.notify_one();
    }
}

fn locked<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Requests that were not finished within the limits, so that asking again and again costs nothing.
static UNFINISHED: Mutex<VecDeque<(Sha256Hash, Instant)>> = Mutex::new(VecDeque::new());

fn unfinished() -> MutexGuard<'static, VecDeque<(Sha256Hash, Instant)>> {
    let mut unfinished = locked(&UNFINISHED);
    unfinished.retain(|(_, at)| at.elapsed() < REMEMBERED);
    unfinished
}

fn name(asked: &[u8], files: &[&[u8]]) -> Sha256Hash {
    let mut all = asked.to_vec();
    for file in files {
        all.extend_from_slice(Sha256Hash::of(file).to_string().as_bytes());
    }
    Sha256Hash::of(&all)
}

/// Asks a process of its own.
pub(crate) fn ask(request: &Request, files: &[&[u8]]) -> Result<Vec<u8>, Failed> {
    const STOPPED: &str = "it needs too much time or memory";
    let asked = serde_json::to_vec(request).expect("a request as JSON");
    if !unfinished().is_empty() && unfinished().iter().any(|(known, _)| *known == name(&asked, files)) {
        return Err(Failed::File(STOPPED.into()));
    }
    let (slots, patience, limits) = request.terms();
    let Some(_slot) = slots.take(patience) else {
        return Err(Failed::Now("too many files are being worked on; try again later".into()));
    };
    let answer = run(program().map_err(away)?, &asked, files, limits).map_err(away)?;
    answer
        .unwrap_or_else(|| {
            let mut unfinished = unfinished();
            if unfinished.len() == FAILURES {
                unfinished.pop_front();
            }
            unfinished.push_back((name(&asked, files), Instant::now()));
            Err(STOPPED.into())
        })
        .map_err(Failed::File)
}

fn away(error: io::Error) -> Failed {
    Failed::Now(format!("no process for the file: {error}"))
}

/// This program, to be started again – on Linux also when its file was replaced by a newer version meanwhile.
fn program() -> io::Result<Command> {
    let path = if cfg!(target_os = "linux") { "/proc/self/exe".into() } else { env::current_exe()? };
    let mut command = Command::new(path);
    // Nothing of the environment: a server's holds keys.
    command.arg(ARGUMENT).env_clear();
    #[cfg(windows)]
    command.envs(env::var_os("SystemRoot").map(|root| ("SystemRoot", root)));
    Ok(command)
}

/// Starts `command` with a request; its answer, or none if it did not finish.
fn run(
    mut command: Command,
    asked: &[u8],
    files: &[&[u8]],
    limits: Limits,
) -> io::Result<Option<Result<Vec<u8>, String>>> {
    let child = command.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn()?;
    // Ended whatever happens here.
    let mut child = Ended(child);
    let (mut input, mut output) = (child.0.stdin.take().expect("piped"), child.0.stdout.take().expect("piped"));
    let until = Instant::now() + limits.in_all;
    let answer = thread::scope(|scope| {
        scope.spawn(move || {
            // It may end before it has read everything; then there is no answer either.
            let _ = [asked].iter().chain(files).try_for_each(|part| {
                input.write_all(&(part.len() as u64).to_le_bytes())?;
                input.write_all(part)
            });
        });
        let (said, heard) = mpsc::channel();
        scope.spawn(move || {
            let mut tag = [PAGE];
            while output.read_exact(&mut tag).is_ok() {
                let mut answer = Vec::new();
                if tag[0] != PAGE && output.by_ref().take(ANSWER).read_to_end(&mut answer).is_err() {
                    return;
                }
                if said.send((tag[0], answer)).is_err() || tag[0] != PAGE {
                    return;
                }
            }
        });
        let answer = loop {
            match heard.recv_timeout(limits.page.min(until.saturating_duration_since(Instant::now()))) {
                Ok((PAGE, _)) => {}
                Ok((tag, answer)) => break Some((tag, answer)),
                Err(_) => break None,
            }
        };
        if answer.is_none() {
            // So that the threads end, too.
            let _ = child.0.kill();
        }
        answer
    });
    // An answer cut short is none. It has nothing to do any more once its output has ended.
    let Some((tag, answer)) = answer else { return Ok(None) };
    if answer.len() as u64 == ANSWER || !child.0.wait()?.success() {
        return Ok(None);
    }
    Ok(Some(match tag {
        DONE => Ok(answer),
        _ => Err(String::from_utf8_lossy(&answer).into_owned()),
    }))
}

struct Ended(Child);

impl Drop for Ended {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// The other side: reads the request, works on it and answers.
fn answer() -> io::Result<()> {
    let mut input = io::stdin().lock();
    let mut part = || -> io::Result<Option<Vec<u8>>> {
        let mut length = [0; 8];
        match input.read_exact(&mut length) {
            Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => return Ok(None),
            read => read?,
        }
        let length = u64::from_le_bytes(length);
        let mut part = Vec::new();
        if input.by_ref().take(length).read_to_end(&mut part)? as u64 != length {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        Ok(Some(part))
    };
    let asked = part()?.ok_or(io::ErrorKind::UnexpectedEof)?;
    let request: Request = serde_json::from_slice(&asked)?;
    let mut files = Vec::new();
    while let Some(file) = part()? {
        files.push(file);
    }
    if files.is_empty() {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let page = || {
        let mut output = io::stdout().lock();
        // If nobody listens any more, there is nothing left to do.
        if output.write_all(&[PAGE]).and_then(|()| output.flush()).is_err() {
            std::process::exit(1);
        }
    };
    let (tag, answer) = match request.answer(&files, page) {
        Ok(answer) => (DONE, answer),
        Err(why) => (REFUSED, why.into_bytes()),
    };
    let mut output = io::stdout().lock();
    output.write_all(&[tag])?;
    output.write_all(&answer)?;
    output.flush()
}

/// The limits of this process. The memory is what the system can hold it to; the time on the processor is for the case
/// that the program that waits is gone. Where a limit cannot be set, the others are left.
#[cfg(unix)]
fn limit() {
    use rustix::process::{Resource, Rlimit, getrlimit, setrlimit};

    let set = |resource: Resource, limit: u64| {
        let most = getrlimit(resource).maximum;
        setrlimit(resource, Rlimit { current: Some(most.map_or(limit, |most| limit.min(most))), maximum: most })
    };
    // No file of its memory: the document would be in it.
    let _ = set(Resource::Core, 0);
    let _ = set(Resource::Cpu, READING.in_all.as_secs() * 2);
    // If the memory of the whole machine or container is used up, this process is to go, not the one that waits.
    #[cfg(target_os = "linux")]
    let _ = std::fs::write("/proc/self/oom_score_adj", "1000");
    let mut used = 0;
    if cfg!(target_vendor = "apple") {
        // Here the memory counts what the system maps into every process, hundreds of gigabytes. A limit below what is
        // mapped already is refused: that finds it.
        let mut above = 1 << 46;
        while above - used > 1 << 26 {
            let middle = used + (above - used) / 2;
            match set(Resource::As, middle) {
                Ok(()) => above = middle,
                Err(_) => used = middle,
            }
        }
        used = above;
    }
    let _ = set(Resource::As, used + MEMORY);
}

/// Windows holds a process to its memory only through a job, which needs code that is not safe (OPEN): there the time
/// alone is limited.
#[cfg(not(unix))]
fn limit() {}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    /// A process that behaves as `script` says.
    fn sh(script: &str, page: u64, in_all: u64) -> Option<Result<Vec<u8>, String>> {
        let mut command = Command::new("/bin/sh");
        command.args(["-c", script]);
        let limits = Limits { page: Duration::from_millis(page), in_all: Duration::from_millis(in_all) };
        run(command, b"{}", &[b"file"], limits).unwrap()
    }

    #[test]
    fn an_answer_counts_only_if_it_is_whole_and_in_time() {
        assert_eq!(sh(r"printf '\000\000\001text'", 5000, 5000), Some(Ok(b"text".to_vec())));
        assert_eq!(sh(r"printf '\002not a PDF'", 5000, 5000), Some(Err("not a PDF".into())));
        assert_eq!(sh(r"printf '\001half'; exit 3", 5000, 5000), None);
        assert_eq!(sh(r"printf '\000'", 5000, 5000), None);
        assert_eq!(sh("kill -9 $$", 5000, 5000), None);

        let start = Instant::now();
        assert_eq!(sh("exec sleep 60", 200, 60_000), None);
        // One that says something all the time has an end, too.
        assert_eq!(sh(r"while printf '\000'; do sleep 0.05; done", 10_000, 500), None);
        assert!(start.elapsed() < Duration::from_secs(20), "{:?}", start.elapsed());
    }

    #[test]
    fn only_so_many_at_once() {
        let slots = Slots::new();
        let mut held = Vec::new();
        while let Some(slot) = slots.take(Some(Duration::from_millis(1))) {
            held.push(slot);
        }
        assert!((1..=4).contains(&held.len()));
        held.pop();
        assert!(slots.take(Some(Duration::from_millis(1))).is_some());
    }
}
