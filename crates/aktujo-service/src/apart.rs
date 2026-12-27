// SPDX-License-Identifier: MIT
//! Files are read and drawn in a process of their own, with limits. Whoever may add a document can bring one that was
//! made to take all memory or to be drawn without end; neither can be stopped from within. So a program that calls
//! [`work_apart`] first in its `main` starts itself once more for each file: that process has nothing but the file,
//! may take only so much memory ([`Share`]) and only so long for a page ([`Limits`]) – if it takes more, it ends, and the
//! document is one that could not be read.
//!
//! What is asked goes through its standard input – the request as JSON and the files, each after its length – and the
//! answer through its standard output: a byte [`PAGE`] after each page, then [`DONE`] or [`REFUSED`] with the answer or
//! the reason up to the end.

use std::{
    collections::VecDeque,
    env, io,
    io::{Read, Write},
    process::{Child, Command, Stdio},
    sync::{
        Condvar, Mutex, MutexGuard, OnceLock,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};

use kernoid_core::Sha256Hash;
use serde::{Deserialize, Serialize};

use crate::AppError;

/// The argument that makes the program one that works on a file for itself.
const ARGUMENT: &str = "--work-apart";
/// The most memory such a process may take. A sheet of A0 scanned at 600 dpi takes about 600 MB.
const MOST: u64 = 2 << 30;
/// Rather fewer processes at once than less memory for each than this.
const PLENTY: u64 = 1 << 30;
/// What each may take however little there is: less, and ordinary scans could not be read.
const LEAST: u64 = 512 << 20;
/// How long a file may take.
#[derive(Clone, Copy)]
struct Limits {
    page: Duration,
    in_all: Duration,
}

/// To read at first: most files need less, and those that need more do not hold up the others.
const FIRST: Limits = Limits { page: Duration::from_secs(20), in_all: Duration::from_secs(20) };
/// To read in the end: a large sheet or a scan of many pages takes its time on a slow machine that is busy.
const READING: Limits = Limits { page: Duration::from_secs(300), in_all: Duration::from_secs(1800) };
/// To draw: somebody waits for it.
#[cfg(feature = "scan")]
const DRAWING: Limits = Limits { page: Duration::from_secs(60), in_all: Duration::from_secs(600) };
/// How often whoever waits looks whether it still has to.
const LOOK: Duration = Duration::from_millis(500);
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
    /// The text of a file, with OCR or without – as long as it takes (`patient`), or only what is done soon.
    Read { media_type: String, ocr: bool, patient: bool },
    /// Something of `improving`.
    #[cfg(feature = "scan")]
    Scan(crate::improving::Asked),
}

impl Request {
    fn answer(self, files: &[Vec<u8>], page: impl FnMut()) -> Result<Vec<u8>, String> {
        match self {
            Request::Read { media_type, ocr, .. } => crate::reading::answer(&files[0], &media_type, ocr, page),
            #[cfg(feature = "scan")]
            Request::Scan(asked) => asked.answer(files, page).map_err(|e| e.to_string()),
        }
    }

    /// Where it has to wait for its turn, how long it does, and what the work may take. What takes long has a place of
    /// its own, so that it holds up neither the other files nor whoever looks at a page.
    fn terms(&self) -> (&'static Slots, Option<Duration>, Limits) {
        static READ: Slots = Slots::new();
        static LONG: Slots = Slots::new();
        #[cfg(feature = "scan")]
        static DRAWN: Slots = Slots::new();
        match self {
            Request::Read { patient: false, .. } => (&READ, None, FIRST),
            Request::Read { patient: true, .. } => (&LONG, None, READING),
            #[cfg(feature = "scan")]
            Request::Scan(_) => (&DRAWN, Some(DRAWING.page), DRAWING),
        }
    }

    /// How many of its kind run at once.
    fn at_once(&self) -> usize {
        match self {
            Request::Read { patient: true, .. } => 1,
            _ => share().at_once,
        }
    }
}

/// Why there is no answer.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Failed {
    /// The file cannot be read, or was not finished within the limits. Asked again, the answer is the same.
    File(String),
    /// It was not finished soon; it is to be read with patience, after the others.
    Slow,
    /// This time no process could be started, or too many run already.
    Now(String),
}

impl From<Failed> for AppError {
    fn from(failed: Failed) -> Self {
        match failed {
            Failed::File(why) => AppError::Scan(why),
            Failed::Slow => AppError::Busy("it takes longer".into()),
            Failed::Now(why) => AppError::Busy(why),
        }
    }
}

/// What the processes may take of the memory of the machine or the container, all of them together three quarters: where
/// a container is told to end as a whole if its memory is used up (Kubernetes does so), it must not come to that.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Share {
    /// How many read and how many draw at once; one more reads what takes long.
    at_once: usize,
    /// The memory of each.
    memory: u64,
}

impl Share {
    fn of(memory: Option<u64>, cores: usize) -> Self {
        let mut at_once = (cores / 2).clamp(1, 4);
        let Some(memory) = memory else { return Share { at_once, memory: MOST } };
        let each = |at_once: usize| memory / 4 * 3 / (2 * at_once as u64 + 1);
        while at_once > 1 && each(at_once) < PLENTY {
            at_once -= 1;
        }
        Share { at_once, memory: each(at_once).clamp(LEAST, MOST) }
    }

    /// The memory there has to be for this share to hold.
    fn needs(self) -> u64 {
        self.memory * (2 * self.at_once as u64 + 1) / 3 * 4
    }
}

fn share() -> Share {
    static SHARE: OnceLock<Share> = OnceLock::new();
    *SHARE.get_or_init(|| Share::of(memory(), thread::available_parallelism().map_or(1, |n| n.get())))
}

/// If the memory of this machine or container is less than files need: how much there is and how much there should be,
/// in bytes. A file made for it can then use it up, and what happens is up to the system.
pub fn short_of_memory() -> Option<(u64, u64)> {
    let (memory, needs) = (memory()?, share().needs());
    // Not for rounding.
    (memory < needs / 100 * 99).then_some((memory, needs))
}

/// The memory of the machine, or of the container or service this runs in (control groups, version 2), if that is less.
#[cfg(target_os = "linux")]
fn memory() -> Option<u64> {
    let machine = std::fs::read_to_string("/proc/meminfo").ok().and_then(|info| {
        let line = info.lines().find_map(|line| line.strip_prefix("MemTotal:"))?;
        Some(line.trim().strip_suffix("kB")?.trim().parse::<u64>().ok()? * 1024)
    });
    let groups = std::fs::read_to_string("/proc/self/cgroup").unwrap_or_default();
    let group = groups.lines().find_map(|line| line.strip_prefix("0::/")).unwrap_or_default();
    // The limit of each group around it counts, too. In a container the path is empty, or one of outside, not seen here.
    let root = std::path::Path::new("/sys/fs/cgroup");
    let group = root.join(group);
    let limits = group.ancestors().take_while(|path| path.starts_with(root)).filter_map(|path| {
        // `max` where there is none.
        std::fs::read_to_string(path.join("memory.max")).ok()?.trim().parse::<u64>().ok()
    });
    limits.chain(machine).min()
}

/// Elsewhere there are no such containers, and a machine that runs out of memory writes some of it to its disk.
#[cfg(not(target_os = "linux"))]
fn memory() -> Option<u64> {
    None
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

    fn take(&self, most: usize, patience: Duration) -> Option<Slot<'_>> {
        let waited = self.free.wait_timeout_while(locked(&self.taken), patience, |taken| *taken >= most);
        let (mut taken, waited) = waited.unwrap_or_else(|poisoned| poisoned.into_inner());
        if waited.timed_out() {
            return None;
        }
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
#[cfg(feature = "scan")]
pub(crate) fn ask(request: &Request, files: &[&[u8]]) -> Result<Vec<u8>, Failed> {
    ask_until(request, files, &AtomicBool::new(false))
}

/// The same, given up soon after `stop` is set.
pub(crate) fn ask_until(request: &Request, files: &[&[u8]], stop: &AtomicBool) -> Result<Vec<u8>, Failed> {
    const STOPPED: &str = "it needs too much time or memory";
    const STOPPING: &str = "the program is stopping";
    let asked = serde_json::to_vec(request).expect("a request as JSON");
    if !unfinished().is_empty() && unfinished().iter().any(|(known, _)| *known == name(&asked, files)) {
        return Err(Failed::File(STOPPED.into()));
    }
    let (slots, patience, limits) = request.terms();
    let since = Instant::now();
    let _slot = loop {
        if stop.load(Ordering::Relaxed) {
            return Err(Failed::Now(STOPPING.into()));
        }
        match slots.take(request.at_once(), LOOK) {
            Some(slot) => break slot,
            None if patience.is_some_and(|patience| since.elapsed() >= patience) => {
                return Err(Failed::Now("too many files are being worked on; try again later".into()));
            }
            None => {}
        }
    };
    match run(program().map_err(away)?, &asked, files, limits, stop).map_err(away)? {
        Ended::Stopped => Err(Failed::Now(STOPPING.into())),
        Ended::Answered(answer) => answer.map_err(Failed::File),
        Ended::Late if matches!(request, Request::Read { patient: false, .. }) => Err(Failed::Slow),
        Ended::Late | Ended::Died => {
            let mut unfinished = unfinished();
            if unfinished.len() == FAILURES {
                unfinished.pop_front();
            }
            unfinished.push_back((name(&asked, files), Instant::now()));
            Err(Failed::File(STOPPED.into()))
        }
    }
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
    // With glibc each thread would set memory aside, which counts against the limit though nothing is in it.
    #[cfg(target_os = "linux")]
    command.env("MALLOC_ARENA_MAX", "2");
    #[cfg(windows)]
    command.envs(env::var_os("SystemRoot").map(|root| ("SystemRoot", root)));
    Ok(command)
}

/// How a process ended.
#[derive(Debug, PartialEq, Eq)]
enum Ended {
    Answered(Result<Vec<u8>, String>),
    /// It took too long.
    Late,
    /// Nobody waits for it any more.
    Stopped,
    /// By itself, without a whole answer.
    Died,
}

/// Starts `command` with a request, and waits for its answer.
fn run(mut command: Command, asked: &[u8], files: &[&[u8]], limits: Limits, stop: &AtomicBool) -> io::Result<Ended> {
    let child = command.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn()?;
    // Ended whatever happens here.
    let mut child = Running(child);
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
        let mut page = Instant::now() + limits.page;
        let answer = loop {
            let left = page.min(until).saturating_duration_since(Instant::now());
            match heard.recv_timeout(left.min(LOOK)) {
                Ok((PAGE, _)) => page = Instant::now() + limits.page,
                Ok((tag, answer)) => break Ok((tag, answer)),
                Err(mpsc::RecvTimeoutError::Timeout) if stop.load(Ordering::Relaxed) => break Err(Ended::Stopped),
                Err(mpsc::RecvTimeoutError::Timeout) if left > LOOK => {}
                Err(mpsc::RecvTimeoutError::Timeout) => break Err(Ended::Late),
                Err(mpsc::RecvTimeoutError::Disconnected) => break Err(Ended::Died),
            }
        };
        if answer.is_err() {
            // So that the threads end, too.
            let _ = child.0.kill();
        }
        answer
    });
    // An answer cut short is none. It has nothing to do any more once its output has ended.
    let (tag, answer) = match answer {
        Ok(answer) => answer,
        Err(ended) => return Ok(ended),
    };
    if answer.len() as u64 == ANSWER || !child.0.wait()?.success() {
        return Ok(Ended::Died);
    }
    Ok(Ended::Answered(match tag {
        DONE => Ok(answer),
        _ => Err(String::from_utf8_lossy(&answer).into_owned()),
    }))
}

struct Running(Child);

impl Drop for Running {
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
    let _ = set(Resource::As, used + share().memory);
}

/// Windows holds a process to its memory only through a job, which needs code that is not safe (OPEN): there the time
/// alone is limited.
#[cfg(not(unix))]
fn limit() {}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    /// A process that behaves as `script` says.
    fn sh(script: &str, page: u64, in_all: u64) -> Ended {
        let mut command = Command::new("/bin/sh");
        command.args(["-c", script]);
        let limits = Limits { page: Duration::from_millis(page), in_all: Duration::from_millis(in_all) };
        run(command, b"{}", &[b"file"], limits, &AtomicBool::new(false)).unwrap()
    }

    #[test]
    fn an_answer_counts_only_if_it_is_whole_and_in_time() {
        assert_eq!(sh(r"printf '\000\000\001text'", 5000, 5000), Ended::Answered(Ok(b"text".to_vec())));
        assert_eq!(sh(r"printf '\002not a PDF'", 5000, 5000), Ended::Answered(Err("not a PDF".into())));
        assert_eq!(sh(r"printf '\001half'; exit 3", 5000, 5000), Ended::Died);
        assert_eq!(sh(r"printf '\000'", 5000, 5000), Ended::Died);
        assert_eq!(sh("kill -9 $$", 5000, 5000), Ended::Died);

        let start = Instant::now();
        assert_eq!(sh("exec sleep 60", 200, 60_000), Ended::Late);
        // One that says something all the time has an end, too.
        assert_eq!(sh(r"while printf '\000'; do sleep 0.05; done", 10_000, 500), Ended::Late);
        assert!(start.elapsed() < Duration::from_secs(20), "{:?}", start.elapsed());
    }

    #[test]
    fn nobody_waits_for_one_when_the_program_stops() {
        let mut command = Command::new("/bin/sh");
        command.args(["-c", "exec sleep 60"]);
        let start = Instant::now();
        assert_eq!(run(command, b"{}", &[b"file"], READING, &AtomicBool::new(true)).unwrap(), Ended::Stopped);
        assert!(start.elapsed() < Duration::from_secs(20), "{:?}", start.elapsed());
    }

    #[test]
    fn only_so_many_at_once() {
        let slots = Slots::new();
        let soon = Duration::from_millis(1);
        let mut held = Vec::new();
        while let Some(slot) = slots.take(3, soon) {
            held.push(slot);
        }
        assert_eq!(held.len(), 3);
        held.pop();
        assert!(slots.take(3, soon).is_some());
    }

    #[test]
    fn together_they_leave_a_quarter_of_the_memory() {
        const GIB: u64 = 1 << 30;
        assert_eq!(Share::of(None, 16), Share { at_once: 4, memory: MOST });
        assert_eq!(Share::of(Some(64 * GIB), 16), Share { at_once: 4, memory: MOST });
        assert_eq!(Share::of(Some(64 * GIB), 1).at_once, 1);
        for gib in 2..64 {
            for cores in [1, 2, 4, 8, 64] {
                let share = Share::of(Some(gib * GIB), cores);
                let all = share.memory * (2 * share.at_once as u64 + 1);
                assert!(all <= gib * GIB / 4 * 3, "{gib} GiB, {cores} cores: {share:?}");
                assert!(share.at_once == 1 || share.memory >= PLENTY, "{gib} GiB, {cores} cores: {share:?}");
            }
        }
        // Less than that is too little for ordinary files.
        let little = Share::of(Some(GIB), 4);
        assert_eq!((little.memory, little.needs()), (LEAST, 2 * GIB));
    }
}
