// SPDX-License-Identifier: MIT
//! Files are read and drawn in a process of their own, with limits. Whoever may add a document can bring one that was
//! made to take all memory or to be drawn without end; neither can be stopped from within. So a program that calls
//! [`work_apart`] first in its `main` starts itself once more for each file: that process has nothing but the file,
//! may take only so much memory ([`Share`]) and only so long for a page ([`Limits`]) – if it takes more, it ends, and the
//! document is one that could not be read.
//!
//! What is asked goes through its standard input – how many parts there are, then the request as JSON and the files, each
//! after its length – and the answer through its standard output: a byte [`PAGE`] after each page, then [`DONE`] or
//! [`REFUSED`] with the answer or the reason up to the end. The input stays open as long as the program that asked is
//! there: once it is closed, however that program ended, the process ends too ([`end_with_the_program`]).

use std::{
    collections::{BTreeMap, VecDeque},
    env, io,
    io::{Read, Write},
    process::{Child, Command, ExitStatus, Stdio},
    sync::{
        Condvar, Mutex, MutexGuard, OnceLock,
        atomic::{AtomicBool, AtomicU64, Ordering},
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
/// The largest file there is room made for before it is there: what a server takes in one body.
const LARGE: u64 = 256 << 20;

/// How long a file may take.
#[derive(Clone, Copy)]
struct Limits {
    page: Duration,
    in_all: Duration,
    /// The longest answer, in bytes: the program that asked holds it in its own memory.
    answer: u64,
}

/// To read at first: most files need less, and those that need more do not hold up the others.
const FIRST: Limits = Limits { page: Duration::from_secs(20), in_all: Duration::from_secs(20), answer: TEXT };
/// To read in the end: a large sheet or a scan of many pages takes its time on a slow machine that is busy.
const READING: Limits = Limits { page: Duration::from_secs(300), in_all: Duration::from_secs(1800), answer: TEXT };
/// To draw: somebody waits for it.
#[cfg(feature = "scan")]
const DRAWING: Limits = Limits { page: Duration::from_secs(60), in_all: Duration::from_secs(600), answer: 1 << 30 };
/// How long whoever wants to see a page waits for a place: longer than one page may take.
#[cfg(feature = "scan")]
const PATIENCE: Duration = Duration::from_secs(90);
/// How many may wait for a page of one workspace: each keeps a thread of the program.
const WAITING: usize = 64;
/// How often whoever waits looks whether it still has to.
const LOOK: Duration = Duration::from_millis(500);
/// How often the memory of a process is looked at where the system does not hold it to its limit ([`held`]).
const WATCH: Duration = Duration::from_millis(200);
/// Whether that is so. macOS counts only large pieces of memory against the limit, not what comes from the space its
/// allocator has set aside; Windows has limits only through calls that are not safe.
const WATCHED: bool = cfg!(any(target_os = "macos", windows));
/// How long a process may take to end once it has closed its output: one that lives on is ended.
const LEAVING: Duration = Duration::from_secs(10);
/// How often a file is tried whose process a signal from outside ended: a service that is stopped, say, sends it to
/// every process of the program. After that it counts as one that cannot be read, so that it is not read for ever.
const TRIES: usize = 3;
/// The longest text with its positions: some ten thousand pages.
const TEXT: u64 = 128 << 20;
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
        limit(share().memory);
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
    fn answer(self, mut files: Vec<Vec<u8>>, page: impl FnMut()) -> Result<Vec<u8>, String> {
        match self {
            // Handed over, so that it is in memory once.
            Request::Read { media_type, ocr, .. } => {
                crate::reading::answer(files.swap_remove(0), &media_type, ocr, page)
            }
            #[cfg(feature = "scan")]
            Request::Scan(asked) => asked.answer(&files, page).map_err(|e| e.to_string()),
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
            Request::Scan(_) => (&DRAWN, Some(PATIENCE), DRAWING),
        }
    }

    /// The name under which it is remembered that it was not finished: for a picture of a page that of the page, whatever
    /// its size and what is to be improved, for anything else that of the whole request.
    fn name(&self, files: &[&[u8]]) -> Sha256Hash {
        let mut all = match self {
            #[cfg(feature = "scan")]
            Request::Scan(asked) => asked.page().map(|page| format!("page {page} ").into_bytes()),
            Request::Read { .. } => None,
        }
        .unwrap_or_else(|| serde_json::to_vec(self).expect("a request as JSON"));
        for file in files {
            all.extend_from_slice(Sha256Hash::of(file).to_string().as_bytes());
        }
        Sha256Hash::of(&all)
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

/// The memory of the Mac.
#[cfg(target_os = "macos")]
fn memory() -> Option<u64> {
    say("/usr/sbin/sysctl", &["-n", "hw.memsize"])?.trim().parse().ok()
}

/// Elsewhere it is not known (OPEN on Windows), and each may take [`MOST`].
#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn memory() -> Option<u64> {
    None
}

/// What a program of the system says; none if it cannot be started or fails.
fn say(program: &str, arguments: &[&str]) -> Option<String> {
    let mut command = Command::new(program);
    command.args(arguments).env_clear().stdin(Stdio::null());
    #[cfg(windows)]
    command.envs(env::var_os("SystemRoot").map(|root| ("SystemRoot", root)));
    let output = command.output().ok()?;
    output.status.success().then(|| String::from_utf8_lossy(&output.stdout).into_owned())
}

/// How many processes run at once, so that their memory together has a limit too – and whose they are, so that nobody
/// takes all places: each workspace, an organisation in a server, has at most half of them, and those who wait take
/// turns.
struct Slots {
    queue: Mutex<Queue>,
    changed: Condvar,
}

struct Queue {
    /// Counts who came and who went on.
    clock: u64,
    /// Whose work runs.
    running: Vec<u64>,
    /// Who waits: when they came, and whose work it is.
    waiting: Vec<(u64, u64)>,
    /// When each workspace had its last turn, as long as anything runs or waits.
    turns: BTreeMap<u64, u64>,
}

impl Queue {
    /// Whether it is the turn of the one who came at `came`: of those with a place left, of the workspace whose last turn
    /// is the longest ago.
    fn is_next(&self, came: u64, most: usize) -> bool {
        let has_place = |whose: u64| self.running.iter().filter(|r| **r == whose).count() < most.div_ceil(2);
        let waiting = self.waiting.iter().filter(|(_, whose)| has_place(*whose));
        let next = waiting.min_by_key(|(came, whose)| (self.turns.get(whose).copied().unwrap_or(0), *came));
        self.running.len() < most && next.is_some_and(|(next, _)| *next == came)
    }
}

struct Slot<'a>(&'a Slots, u64);

impl Slots {
    const fn new() -> Self {
        let queue = Queue { clock: 0, running: Vec::new(), waiting: Vec::new(), turns: BTreeMap::new() };
        Slots { queue: Mutex::new(queue), changed: Condvar::new() }
    }

    /// A place for work of `whose`, once it is its turn; none if that takes longer than `patience`, or `stop` is set.
    fn take(&self, whose: u64, most: usize, patience: Option<Duration>, stop: &AtomicBool) -> Option<Slot<'_>> {
        let since = Instant::now();
        let mut queue = locked(&self.queue);
        if patience.is_some() && queue.waiting.iter().filter(|(_, waits)| *waits == whose).count() >= WAITING {
            return None;
        }
        queue.clock += 1;
        let came = queue.clock;
        queue.waiting.push((came, whose));
        let has_place = loop {
            if queue.is_next(came, most) {
                break true;
            }
            let left = patience.map_or(LOOK, |patience| patience.saturating_sub(since.elapsed()));
            if left.is_zero() || stop.load(Ordering::Relaxed) {
                break false;
            }
            queue = self.changed.wait_timeout(queue, left.min(LOOK)).unwrap_or_else(|poisoned| poisoned.into_inner()).0;
        };
        queue.waiting.retain(|(waiting, _)| *waiting != came);
        if has_place {
            queue.running.push(whose);
            queue.clock += 1;
            let now = queue.clock;
            queue.turns.insert(whose, now);
        }
        drop(queue);
        // Another may be next now.
        self.changed.notify_all();
        // Made only if it has one: dropped, a slot gives a place back.
        has_place.then(|| Slot(self, whose))
    }
}

impl Drop for Slot<'_> {
    fn drop(&mut self) {
        let mut queue = locked(&self.0.queue);
        if let Some(at) = queue.running.iter().position(|whose| *whose == self.1) {
            queue.running.swap_remove(at);
        }
        if queue.running.is_empty() && queue.waiting.is_empty() {
            queue.turns.clear();
        }
        drop(queue);
        self.0.changed.notify_all();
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

/// A number for a workspace, to tell whose work it is; 0 is nobody's.
pub(crate) fn whose() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

/// Asks a process of its own, for the workspace `whose`.
#[cfg(feature = "scan")]
pub(crate) fn ask(request: &Request, files: &[&[u8]], whose: u64) -> Result<Vec<u8>, Failed> {
    ask_until(request, files, whose, &AtomicBool::new(false))
}

/// The same, given up soon after `stop` is set.
pub(crate) fn ask_until(request: &Request, files: &[&[u8]], whose: u64, stop: &AtomicBool) -> Result<Vec<u8>, Failed> {
    const STOPPED: &str = "it needs too much time or memory";
    const TOO_MUCH: &str = "it needs too much memory";
    const STOPPING: &str = "the program is stopping";
    const BUSY: &str = "too many files are being worked on; try again later";
    let asked = serde_json::to_vec(request).expect("a request as JSON");
    let known_unfinished = || {
        let some = !unfinished().is_empty();
        some && {
            let name = request.name(files);
            unfinished().iter().any(|(known, _)| *known == name)
        }
    };
    if known_unfinished() {
        return Err(Failed::File(STOPPED.into()));
    }
    let (slots, patience, limits) = request.terms();
    let Some(_slot) = slots.take(whose, request.at_once(), patience, stop) else {
        let stopping = stop.load(Ordering::Relaxed);
        return Err(Failed::Now(if stopping { STOPPING } else { BUSY }.into()));
    };
    // Meanwhile another may have found out.
    if known_unfinished() {
        return Err(Failed::File(STOPPED.into()));
    }
    let once = || run(program()?, &asked, files, limits, share().memory, stop);
    match unless_stopping(once, stop).map_err(away)? {
        Ended::Stopped => Err(Failed::Now(STOPPING.into())),
        Ended::Answered(answer) => answer.map_err(Failed::File),
        Ended::Late if matches!(request, Request::Read { patient: false, .. }) => Err(Failed::Slow),
        ended @ (Ended::Late | Ended::TooMuch | Ended::Died) => {
            let name = request.name(files);
            let mut unfinished = unfinished();
            if unfinished.len() == FAILURES {
                unfinished.pop_front();
            }
            unfinished.push_back((name, Instant::now()));
            Err(Failed::File(if ended == Ended::TooMuch { TOO_MUCH } else { STOPPED }.into()))
        }
    }
}

/// Does the work `once` – again if a signal from outside ended its process, [`TRIES`] times at most. What goes wrong
/// while the program itself stops says nothing about the file: the program may hear of it a moment after its processes.
fn unless_stopping(mut once: impl FnMut() -> io::Result<Ended>, stop: &AtomicBool) -> io::Result<Ended> {
    for _ in 0..TRIES {
        let ended = once()?;
        if matches!(ended, Ended::Answered(_)) {
            return Ok(ended);
        }
        if matches!(ended, Ended::Stopped | Ended::Died) {
            let since = Instant::now();
            while !stop.load(Ordering::Relaxed) && since.elapsed() < LOOK {
                thread::sleep(LOOK / 50);
            }
        }
        if stop.load(Ordering::Relaxed) {
            return Ok(Ended::Stopped);
        }
        if ended != Ended::Stopped {
            return Ok(ended);
        }
    }
    Ok(Ended::Died)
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
    // With glibc a second thread would set memory aside, which counts against the limit though nothing is in it.
    #[cfg(target_os = "linux")]
    command.env("MALLOC_ARENA_MAX", "1");
    #[cfg(windows)]
    command.envs(env::var_os("SystemRoot").map(|root| ("SystemRoot", root)));
    // Ctrl-C in a terminal is for the program, which ends its processes itself.
    #[cfg(unix)]
    std::os::unix::process::CommandExt::process_group(&mut command, 0);
    // The same with a console of its own, without a window (`CREATE_NO_WINDOW`). Not tried on Windows yet (OPEN).
    #[cfg(windows)]
    std::os::windows::process::CommandExt::creation_flags(&mut command, 0x0800_0000);
    Ok(command)
}

/// How a process ended.
#[derive(Debug, PartialEq, Eq)]
enum Ended {
    Answered(Result<Vec<u8>, String>),
    /// It took too long.
    Late,
    /// It took more memory than it may, and was seen at it.
    TooMuch,
    /// Nobody waits for it any more, or somebody else ended it ([`from_outside`]).
    Stopped,
    /// By itself, without a whole answer.
    Died,
}

/// How a process without a whole answer ended, once it has.
fn without_answer(status: Option<ExitStatus>) -> Ended {
    if status.is_some_and(from_outside) { Ended::Stopped } else { Ended::Died }
}

/// Whether a process was told to end, as every process of a program is when it is stopped: by SIGHUP, SIGINT or
/// SIGTERM. Not by SIGKILL, which is also how the system ends one that takes too much memory.
#[cfg(unix)]
fn from_outside(status: ExitStatus) -> bool {
    matches!(std::os::unix::process::ExitStatusExt::signal(&status), Some(1 | 2 | 15))
}

/// The same on Windows, where Ctrl-C leaves its own exit code (`STATUS_CONTROL_C_EXIT`).
#[cfg(not(unix))]
fn from_outside(status: ExitStatus) -> bool {
    status.code() == Some(0xC000_013A_u32 as i32)
}

/// The memory a process holds, as a program of the system says; none if that does not work, or the process has ended.
/// macOS writes what is not used for a while in less space, and then `ps` no longer counts it: `footprint` does.
fn held(process: u32) -> Option<u64> {
    let process = process.to_string();
    if cfg!(windows) {
        // Not tried on Windows yet (OPEN).
        let folder = env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into());
        let of = format!("PID eq {process}");
        return working_set(&say(&format!(r"{folder}\System32\tasklist.exe"), &["/FI", &of, "/FO", "CSV", "/NH"])?);
    }
    let said = say("/usr/bin/footprint", &["--noCategories", "-f", "bytes", "-p", &process]);
    if let Some(bytes) = said.as_deref().and_then(footprint) {
        return Some(bytes);
    }
    say("/bin/ps", &["-o", "rss=", "-p", &process])?.trim().parse::<u64>().ok().map(|kib| kib * 1024)
}

/// The bytes in what `footprint` says.
fn footprint(said: &str) -> Option<u64> {
    let line = said.lines().find_map(|line| line.trim().strip_prefix("phys_footprint:"))?;
    line.split_whitespace().next()?.parse().ok()
}

/// The bytes in what `tasklist` says of one process: the last column, in KB, with the separators of the user's language.
fn working_set(said: &str) -> Option<u64> {
    let (_, last) = said.trim().strip_suffix('"')?.rsplit_once('"')?;
    let digits: String = last.chars().filter(char::is_ascii_digit).collect();
    digits.parse::<u64>().ok().map(|kib| kib * 1024)
}

/// Starts `command` with a request, and waits for its answer. It may take so much `memory`: where the system does not see
/// to that ([`WATCHED`]), it is looked at while it works.
fn run(
    mut command: Command,
    asked: &[u8],
    files: &[&[u8]],
    limits: Limits,
    memory: u64,
    stop: &AtomicBool,
) -> io::Result<Ended> {
    let child = command.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn()?;
    // Ended whatever happens here.
    let mut child = Running(child);
    let (mut input, mut output) = (child.0.stdin.take().expect("piped"), child.0.stdout.take().expect("piped"));
    let until = Instant::now() + limits.in_all;
    let answer = thread::scope(|scope| {
        // Lent, not given: closed, it says that this program is gone.
        let input = &mut input;
        scope.spawn(move || {
            // It may end before it has read everything; then there is no answer either.
            let _ = input.write_all(&(files.len() as u64 + 1).to_le_bytes());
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
                if tag[0] != PAGE && output.by_ref().take(limits.answer).read_to_end(&mut answer).is_err() {
                    return;
                }
                if said.send((tag[0], answer)).is_err() || tag[0] != PAGE {
                    return;
                }
            }
        });
        let mut page = Instant::now() + limits.page;
        let mut looked = Instant::now();
        let pause = if WATCHED { WATCH } else { LOOK };
        let answer = loop {
            if WATCHED && looked.elapsed() >= WATCH {
                if held(child.0.id()).is_some_and(|held| held > memory) {
                    break Err(Ended::TooMuch);
                }
                looked = Instant::now();
            }
            let left = page.min(until).saturating_duration_since(Instant::now());
            match heard.recv_timeout(left.min(pause)) {
                Ok((PAGE, _)) => page = Instant::now() + limits.page,
                Ok((tag, answer)) => break Ok((tag, answer)),
                Err(mpsc::RecvTimeoutError::Timeout) if stop.load(Ordering::Relaxed) => break Err(Ended::Stopped),
                Err(mpsc::RecvTimeoutError::Timeout) if left > pause => {}
                Err(mpsc::RecvTimeoutError::Timeout) => break Err(Ended::Late),
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    break Err(without_answer(child.ended_soon()));
                }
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
    if answer.len() as u64 == limits.answer {
        return Ok(Ended::Died);
    }
    let status = child.ended_soon();
    if !status.is_some_and(|status| status.success()) {
        return Ok(without_answer(status));
    }
    Ok(Ended::Answered(match tag {
        DONE => Ok(answer),
        _ => Err(String::from_utf8_lossy(&answer).into_owned()),
    }))
}

struct Running(Child);

impl Running {
    /// How the process ended, now that its output is closed; none if it lives on.
    fn ended_soon(&mut self) -> Option<ExitStatus> {
        let since = Instant::now();
        loop {
            match self.0.try_wait() {
                Ok(None) if since.elapsed() < LEAVING => thread::sleep(Duration::from_millis(5)),
                ended => return ended.ok().flatten(),
            }
        }
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// A number of what is asked.
fn number(input: &mut impl Read) -> io::Result<u64> {
    let mut number = [0; 8];
    input.read_exact(&mut number)?;
    Ok(u64::from_le_bytes(number))
}

/// The next part of what is asked, after its length.
fn part(input: &mut impl Read) -> io::Result<Vec<u8>> {
    let length = number(input)?;
    let mut part = Vec::new();
    // Room for all of it at once: a buffer that grows takes up to three times as much. A length that cannot be true
    // takes no more than a large file does.
    part.try_reserve_exact(length.min(LARGE) as usize)?;
    if input.take(length).read_to_end(&mut part)? as u64 != length {
        return Err(io::ErrorKind::UnexpectedEof.into());
    }
    Ok(part)
}

/// Ends this process as soon as the program that asked is gone – ended at once, too, when it can tell nobody: the system
/// closes the input then. The work itself may be one that never comes back, so a thread of its own waits for that.
fn end_with_the_program() -> io::Result<()> {
    let wait = || {
        // Nothing more is sent.
        let _ = io::stdin().read_exact(&mut [0]);
        std::process::exit(1);
    };
    // It does nothing else, and its stack counts against the limit.
    thread::Builder::new().stack_size(64 << 10).spawn(wait).map(drop)
}

/// The other side: reads the request, works on it and answers.
fn answer() -> io::Result<()> {
    let mut input = io::stdin().lock();
    let parts = number(&mut input)?;
    let request: Request = serde_json::from_slice(&part(&mut input)?)?;
    let files = (1..parts).map(|_| part(&mut input)).collect::<io::Result<Vec<_>>>()?;
    drop(input);
    if files.is_empty() {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    // Until here the input itself says so.
    end_with_the_program()?;
    let page = || {
        let mut output = io::stdout().lock();
        // If nobody listens any more, there is nothing left to do.
        if output.write_all(&[PAGE]).and_then(|()| output.flush()).is_err() {
            std::process::exit(1);
        }
    };
    let (tag, answer) = match request.answer(files, page) {
        Ok(answer) => (DONE, answer),
        Err(why) => (REFUSED, why.into_bytes()),
    };
    let mut output = io::stdout().lock();
    output.write_all(&[tag])?;
    output.write_all(&answer)?;
    output.flush()
}

/// The limits of this process. The memory is what the system can hold it to; the time on the processor is for the case
/// that nobody ends it, neither the program that waits nor [`end_with_the_program`]. Where a limit cannot be set, the
/// others are left.
#[cfg(unix)]
fn limit(memory: u64) {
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
    let _ = set(Resource::As, used + memory);
}

/// Windows holds a process to its memory only through a job, which needs code that is not safe: there it is looked at
/// while it works ([`WATCHED`]).
#[cfg(not(unix))]
fn limit(_: u64) {}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    /// A process that behaves as `script` says.
    fn sh(script: &str, page: u64, in_all: u64) -> Ended {
        let mut command = Command::new("/bin/sh");
        command.args(["-c", script]);
        let limits = Limits { page: Duration::from_millis(page), in_all: Duration::from_millis(in_all), answer: 1000 };
        run(command, b"{}", &[b"file"], limits, MOST, &AtomicBool::new(false)).unwrap()
    }

    #[test]
    fn an_answer_counts_only_if_it_is_whole_and_in_time() {
        assert_eq!(sh(r"printf '\000\000\001text'", 5000, 5000), Ended::Answered(Ok(b"text".to_vec())));
        assert_eq!(sh(r"printf '\002not a PDF'", 5000, 5000), Ended::Answered(Err("not a PDF".into())));
        assert_eq!(sh(r"printf '\001half'; exit 3", 5000, 5000), Ended::Died);
        assert_eq!(sh(r"printf '\000'", 5000, 5000), Ended::Died);
        assert_eq!(sh("kill -9 $$", 5000, 5000), Ended::Died);
        assert_eq!(sh(r"printf '\001%2000s' long", 5000, 5000), Ended::Died);

        let start = Instant::now();
        assert_eq!(sh("exec sleep 60", 200, 60_000), Ended::Late);
        // One that says something all the time has an end, too.
        assert_eq!(sh(r"while printf '\000'; do sleep 0.05; done", 10_000, 500), Ended::Late);
        assert!(start.elapsed() < Duration::from_secs(20), "{:?}", start.elapsed());
    }

    #[test]
    fn one_that_is_told_to_end_is_no_bad_file() {
        for signal in ["HUP", "INT", "TERM"] {
            // Before an answer, between pages, and in the middle of an answer.
            for said in ["", r"printf '\000'; ", r"printf '\001half'; "] {
                assert_eq!(sh(&format!("{said}kill -{signal} $$"), 60_000, 60_000), Ended::Stopped, "{said}{signal}");
            }
        }
        // As the system does where memory is short.
        assert_eq!(sh(r"printf '\001half'; kill -KILL $$", 60_000, 60_000), Ended::Died);
        // One that says no more, but lives on, is not waited for.
        let start = Instant::now();
        for said in ["", r"printf '\001text'; "] {
            assert_eq!(sh(&format!("{said}exec sleep 300 >&-"), 200_000, 200_000), Ended::Died, "{said}");
        }
        assert!(start.elapsed() < Duration::from_secs(120), "{:?}", start.elapsed());
    }

    #[test]
    fn what_goes_wrong_while_the_program_stops_is_not_the_files_fault() {
        let ends = |ended: fn() -> Ended, stop: &AtomicBool| {
            let mut times = 0;
            let once = || {
                times += 1;
                Ok(ended())
            };
            (unless_stopping(once, stop).unwrap(), times)
        };
        let going = AtomicBool::new(false);
        assert_eq!(ends(|| Ended::Died, &going), (Ended::Died, 1));
        assert_eq!(ends(|| Ended::TooMuch, &going), (Ended::TooMuch, 1));
        // Told to end again and again, though the program goes on: not for ever.
        assert_eq!(ends(|| Ended::Stopped, &going), (Ended::Died, TRIES));
        let mut answers = [Ended::Answered(Ok(vec![1])), Ended::Stopped].into_iter();
        let once = || Ok(answers.next_back().expect("tried once more"));
        assert_eq!(unless_stopping(once, &going).unwrap(), Ended::Answered(Ok(vec![1])));

        for ended in [|| Ended::Died, || Ended::Stopped, || Ended::Late] {
            assert_eq!(ends(ended, &AtomicBool::new(true)), (Ended::Stopped, 1));
        }
        // The program hears of it a moment after the process.
        for ended in [|| Ended::Died, || Ended::Stopped] {
            let stop = AtomicBool::new(false);
            thread::scope(|scope| {
                scope.spawn(|| {
                    thread::sleep(LOOK / 10);
                    stop.store(true, Ordering::Relaxed);
                });
                assert_eq!(ends(ended, &stop), (Ended::Stopped, 1));
            });
        }
    }

    #[test]
    fn nobody_waits_for_one_when_the_program_stops() {
        let mut command = Command::new("/bin/sh");
        command.args(["-c", "exec sleep 60"]);
        let start = Instant::now();
        assert_eq!(run(command, b"{}", &[b"file"], READING, MOST, &AtomicBool::new(true)).unwrap(), Ended::Stopped);
        assert!(start.elapsed() < Duration::from_secs(20), "{:?}", start.elapsed());
    }

    #[test]
    fn nobody_takes_all_places_and_those_who_wait_take_turns() {
        static PLACES: Slots = Slots::new();
        let going = AtomicBool::new(false);
        let take = |whose| PLACES.take(whose, 4, Some(Duration::from_millis(1)), &going);
        let first = [take(1).unwrap(), take(1).unwrap()];
        assert!(take(1).is_none(), "half of them");
        let others = [take(2).unwrap(), take(3).unwrap()];
        assert!(take(4).is_none(), "all of them");
        assert!(take(4).is_none(), "who got none gives none back");
        drop((first, others));
        assert!(PLACES.take(1, 1, Some(Duration::ZERO), &going).is_some(), "the only one");

        let queue = |running: &[u64], waiting: &[(u64, u64)], turns: &[(u64, u64)]| Queue {
            clock: 100,
            running: running.to_vec(),
            waiting: waiting.to_vec(),
            turns: turns.iter().copied().collect(),
        };
        // The first had a turn, so the second is next though it came later; then whoever came first.
        let two = queue(&[], &[(1, 1), (2, 1), (3, 2)], &[(1, 50)]);
        assert_eq!([1, 2, 3].map(|came| two.is_next(came, 1)), [false, false, true]);
        let two = queue(&[], &[(1, 1), (2, 1), (3, 2)], &[(1, 50), (2, 51)]);
        assert_eq!([1, 2, 3].map(|came| two.is_next(came, 1)), [true, false, false]);
        // Who has half of the places does not hold up the others.
        let two = queue(&[1, 1], &[(1, 1), (3, 2)], &[(2, 51)]);
        assert_eq!([1, 3].map(|came| two.is_next(came, 4)), [false, true]);
    }

    #[test]
    fn who_floods_a_place_holds_up_the_others_by_one_turn() {
        static PLACE: Slots = Slots::new();
        let patience = Some(Duration::from_secs(60));
        let waiting = || locked(&PLACE.queue).waiting.len();
        let held = PLACE.take(1, 1, patience, &AtomicBool::new(false)).unwrap();
        let (came, order) = mpsc::channel();
        thread::scope(|scope| {
            for n in 0..=WAITING {
                let (whose, came) = (if n < WAITING { 1 } else { 2 }, came.clone());
                scope.spawn(move || {
                    let _place = PLACE.take(whose, 1, patience, &AtomicBool::new(false)).expect("its turn comes");
                    came.send(whose).unwrap();
                });
                while waiting() <= n {
                    thread::yield_now();
                }
            }
            let start = Instant::now();
            assert!(PLACE.take(1, 1, patience, &AtomicBool::new(false)).is_none(), "too many wait already");
            assert!(start.elapsed() < Duration::from_secs(30), "that is said at once");
            drop(held);
        });
        drop(came);
        let order: Vec<u64> = order.iter().collect();
        assert_eq!((order.len(), order[0]), (WAITING + 1, 2), "the other one first, though it came last");
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn the_memory_of_a_mac_is_known() {
        let memory = memory().unwrap();
        assert!(memory >= 4 << 30 && memory.is_multiple_of(1 << 30), "{memory}");
        assert_eq!(short_of_memory(), None);
    }

    #[test]
    fn what_the_system_says_of_memory_is_understood() {
        let said = "====\nx [7]: 64-bit    Footprint: 1032192 B (16384 bytes per page)\n====\n\nAuxiliary data:\n    \
                    phys_footprint: 1032192 B\n    phys_footprint_peak: 1130000 B\n";
        assert_eq!(footprint(said), Some(1_032_192));
        assert_eq!(footprint("footprint: Unable to find pid"), None);
        for size in ["1,234 K", "1.234 K", "1\u{a0}234 K", "1234 K"] {
            let said = format!("\"aktujo.exe\",\"4711\",\"Console\",\"1\",\"{size}\"\r\n");
            assert_eq!(working_set(&said), Some(1234 * 1024), "{size}");
        }
        assert_eq!(working_set("INFO: No tasks are running which match the specified criteria.\r\n"), None);
    }

    /// Memory taken in small pieces, which macOS does not count against the limit of a process.
    #[test]
    fn who_takes_memory_in_small_pieces_is_stopped_too() {
        const HERE: &str = "AKTUJO_TEST_SMALL_PIECES";
        if env::var_os(HERE).is_some() {
            limit(LEAST);
            // Four times what it may: without an end to it, the test would take all there is.
            let pieces: Vec<Vec<u8>> = (0..4 * LEAST / 100_000).map(|n| vec![n as u8 | 1; 100_000]).collect();
            thread::sleep(Duration::from_secs(5));
            assert!(pieces.iter().all(|piece| piece[99_999] != 0));
            return;
        }
        let mut command = Command::new(env::current_exe().unwrap());
        command.args(["--exact", "apart::tests::who_takes_memory_in_small_pieces_is_stopped_too", "--nocapture"]);
        command.args(["-q"]).env(HERE, "1");
        // What the tests say first is no answer.
        let limits = Limits { page: Duration::from_secs(60), in_all: Duration::from_secs(60), answer: MOST };
        let ended = run(command, b"{}", &[b"file"], limits, LEAST, &AtomicBool::new(false)).unwrap();
        // Where the system sees to it, the process ends by itself.
        assert_eq!(ended, if WATCHED { Ended::TooMuch } else { Ended::Died });
    }

    #[test]
    fn a_file_comes_whole_and_takes_its_own_size() {
        let mut sent = 100_000u64.to_le_bytes().to_vec();
        sent.extend_from_slice(&[7; 100_000]);
        let mut input = sent.as_slice();
        let file = part(&mut input).unwrap();
        assert_eq!((file.len(), file.capacity()), (100_000, 100_000));
        assert_eq!(part(&mut input).unwrap_err().kind(), io::ErrorKind::UnexpectedEof);
        // A length that is not true is no reason to take that much.
        let mut input: &[u8] = &[[0xff; 8].as_slice(), b"few"].concat();
        assert_eq!(part(&mut input).unwrap_err().kind(), io::ErrorKind::UnexpectedEof);
    }

    /// Nearly every line of a page has a width of its own, and what is kept for each must not add up.
    #[cfg(feature = "ocr")]
    #[test]
    fn a_scan_of_many_pages_is_read_in_the_least_memory() {
        const HERE: &str = "AKTUJO_TEST_IN_LITTLE_MEMORY";
        if env::var_os(HERE).is_none() {
            // The limit holds for a process, so this test alone runs again in one of its own.
            let mut command = Command::new(env::current_exe().unwrap());
            command.args(["--exact", "apart::tests::a_scan_of_many_pages_is_read_in_the_least_memory", "--nocapture"]);
            let output = command.env(HERE, "1").env("MALLOC_ARENA_MAX", "1").output().unwrap();
            let said = [output.stdout, output.stderr].concat();
            assert!(output.status.success(), "{}", String::from_utf8_lossy(&said));
            return;
        }
        limit(LEAST);
        let reader = aktujo_extract::Pure::with_models(crate::models::MODELS).unwrap();
        // The text layer is there only to be drawn, and few pixels are drawn soon.
        let options = aktujo_extract::Options { min_words: usize::MAX, dpi: 100, ..Default::default() };
        let read = reader.extract_with(pages(3, 24), "application/pdf", &options, || {}).unwrap();
        assert_eq!(read.pages.len(), 3);
        for page in &read.pages {
            assert!(page.method == aktujo_extract::Method::Ocr && page.lines.len() >= 24, "{page:?}");
        }
        // macOS counts only large pieces of memory against the limit; there it is what the process holds now.
        if cfg!(target_vendor = "apple") {
            let ps = Command::new("/bin/ps").args(["-o", "rss=", "-p", &std::process::id().to_string()]).output();
            let held: u64 = String::from_utf8(ps.unwrap().stdout).unwrap().trim().parse().unwrap();
            assert!(held * 1024 < LEAST, "{held} KiB");
        }
    }

    /// A PDF whose lines are each a little longer than the one before.
    #[cfg(feature = "ocr")]
    fn pages(pages: usize, lines: usize) -> Vec<u8> {
        let kids: Vec<String> = (0..pages).map(|page| format!("{} 0 R", 4 + 2 * page)).collect();
        let mut objects = vec![
            "<< /Type /Catalog /Pages 2 0 R >>".to_owned(),
            format!("<< /Type /Pages /Kids [{}] /Count {pages} >>", kids.join(" ")),
            "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_owned(),
        ];
        for page in 0..pages {
            let shown: Vec<String> = (0..lines)
                .map(|line| format!("(Invoice {}) Tj 0 -29 Td", "1".repeat(2 + page + pages * line)))
                .collect();
            let content = format!("BT /F 12 Tf 50 760 Td {} ET", shown.join(" "));
            objects.push(format!(
                "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 595 842] /Contents {} 0 R /Resources << /Font << /F 3 0 R \
                 >> >> >>",
                5 + 2 * page
            ));
            objects.push(format!("<< /Length {} >>\nstream\n{content}\nendstream", content.len()));
        }
        let mut out = "%PDF-1.4\n".to_owned();
        for (n, object) in objects.iter().enumerate() {
            out += &format!("{} 0 obj\n{object}\nendobj\n", n + 1);
        }
        out += &format!("trailer\n<< /Size {} /Root 1 0 R >>\n%%EOF\n", objects.len() + 1);
        out.into_bytes()
    }

    #[cfg(feature = "scan")]
    #[test]
    fn a_page_is_remembered_whatever_its_size() {
        let page = |page, width| {
            let asked = crate::improving::Asked::PagePng { media_type: "application/pdf".into(), page, width };
            Request::Scan(asked).name(&[b"file"])
        };
        assert_eq!(page(0, 900), page(0, 901));
        assert_ne!(page(0, 900), page(1, 900));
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
        // Macs with 8, 16 and 64 GB. A scan of 50 pages takes some 500 MiB there: each has room for twice that.
        for (gib, cores, at_once, least) in [(8, 8, 2, 1228), (16, 10, 4, 1365), (64, 16, 4, 2048)] {
            let share = Share::of(Some(gib * GIB), cores);
            assert_eq!((share.at_once, share.memory >> 20), (at_once, least), "{gib} GiB");
            assert!(gib * GIB >= share.needs() / 100 * 99, "{gib} GiB: nothing to warn of");
        }
        // Less than that is too little for ordinary files.
        let little = Share::of(Some(GIB), 4);
        assert_eq!((little.memory, little.needs()), (LEAST, 2 * GIB));
    }
}
