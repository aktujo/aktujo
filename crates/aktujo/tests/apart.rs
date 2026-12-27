// SPDX-License-Identifier: AGPL-3.0-or-later
//! The program with files that were made to break it: it goes on, says that they cannot be read, and reads the others.

use std::{
    io::{BufRead, BufReader, Read, Write},
    net::TcpStream,
    process::{Child, Command, Stdio},
    time::{Duration, Instant},
};

use serde_json::Value;

struct Served {
    program: Child,
    address: String,
    space: String,
}

impl Drop for Served {
    fn drop(&mut self) {
        let _ = self.program.kill();
        let _ = self.program.wait();
    }
}

impl Served {
    fn start() -> Self {
        let mut program = Command::new(env!("CARGO_BIN_EXE_aktujo"))
            .args(["serve", "--memory", "--port", "0"])
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut line = String::new();
        BufReader::new(program.stdout.take().unwrap()).read_line(&mut line).unwrap();
        let address = line.split_once("http://").unwrap().1.split_whitespace().next().unwrap().to_owned();
        let mut served = Served { program, address, space: String::new() };
        let (status, space) = served.ask("POST", "/spaces", "application/json", br#"{"name":"Home"}"#);
        assert_eq!(status, 201);
        served.space = json(&space)["id"].as_str().unwrap().to_owned();
        served
    }

    fn ask(&self, method: &str, path: &str, media_type: &str, body: &[u8]) -> (u16, Vec<u8>) {
        let mut stream = TcpStream::connect(&self.address).unwrap();
        stream.set_read_timeout(Some(Duration::from_secs(120))).unwrap();
        let head = format!(
            "{method} /api/v1{path} HTTP/1.0\r\nHost: {}\r\nContent-Type: {media_type}\r\nContent-Length: {}\r\n\r\n",
            self.address,
            body.len()
        );
        stream.write_all(head.as_bytes()).unwrap();
        stream.write_all(body).unwrap();
        let mut answer = Vec::new();
        stream.read_to_end(&mut answer).unwrap();
        let end = answer.windows(4).position(|w| w == b"\r\n\r\n").unwrap();
        let status = std::str::from_utf8(&answer[9..12]).unwrap().parse().unwrap();
        (status, answer.split_off(end + 4))
    }

    /// Adds a PDF; its path.
    fn add(&self, name: &str, pdf: &[u8]) -> String {
        let path = format!("/spaces/{}/documents?name={name}", self.space);
        let (status, added) = self.ask("POST", &path, "application/pdf", pdf);
        assert_eq!(status, 201, "{}", String::from_utf8_lossy(&added));
        format!("/spaces/{}/documents/{}", self.space, json(&added)["document"].as_str().unwrap())
    }

    /// How reading a document went.
    fn read(&self, document: &str) -> String {
        let start = Instant::now();
        loop {
            let (_, view) = self.ask("GET", document, "", b"");
            match json(&view)["reading"].as_str().unwrap() {
                "waiting" | "reading" => {}
                done => return done.to_owned(),
            }
            assert!(start.elapsed() < Duration::from_secs(120), "read in time");
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}

fn json(bytes: &[u8]) -> Value {
    serde_json::from_slice(bytes).unwrap()
}

/// A page with the given entries, and one stream: its contents.
fn pdf(entries: &str, stream_entries: &str, stream: &[u8]) -> Vec<u8> {
    let mut out = b"%PDF-1.7\n1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n2 0 obj\n<< /Type /Pages /Kids [3 0 R] /Count 1 >>\nendobj\n".to_vec();
    write!(out, "3 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 600 800] /Contents 4 0 R {entries} >>\nendobj\n")
        .unwrap();
    write!(out, "4 0 obj\n<< /Length {} {stream_entries} >>\nstream\n", stream.len()).unwrap();
    out.extend_from_slice(stream);
    out.extend_from_slice(b"\nendstream\nendobj\ntrailer\n<< /Root 1 0 R /Size 5 >>\n%%EOF\n");
    out
}

/// A page whose contents unpack to 8 GiB.
fn unpacks_without_end() -> Vec<u8> {
    use miniz_oxide::{DataFormat, MZFlush, deflate::core::CompressorOxide, deflate::stream::deflate};
    // 64 MiB of blanks up to a full flush stand for themselves: the same bytes again are the same blanks again.
    let mut compressor = CompressorOxide::default();
    compressor.set_format_and_level(DataFormat::Raw, 6);
    let mut part = vec![0; 1 << 20];
    let packed = deflate(&mut compressor, &vec![b' '; 64 << 20], &mut part, MZFlush::Full);
    let mut all = vec![0x78, 0x9c];
    for _ in 0..128 {
        all.extend_from_slice(&part[..packed.bytes_written]);
    }
    pdf("", "/Filter /FlateDecode", &all)
}

const FONT: &str = "/Resources << /Font << /F << /Type /Font /Subtype /Type1 /BaseFont /Helvetica >> >> >>";

#[test]
fn a_file_made_to_break_the_program_does_not() {
    let served = Served::start();
    let bad = served.add("bad.pdf", &unpacks_without_end());
    let good = served.add("good.pdf", &pdf(FONT, "", b"BT /F 24 Tf 72 700 Td (Invoice 42 of May) Tj ET"));
    assert_eq!(served.read(&bad), "failed");
    assert_eq!(served.read(&good), "done");

    #[cfg(feature = "ocr")]
    {
        let start = Instant::now();
        for _ in 0..3 {
            let (status, why) = served.ask("GET", &format!("{bad}/versions/1/pages/0"), "", b"");
            assert_eq!(status, 422, "{}", String::from_utf8_lossy(&why));
        }
        // Asked again, it is refused at once.
        assert!(start.elapsed() < Duration::from_secs(60), "{:?}", start.elapsed());
        let (status, page) = served.ask("GET", &format!("{good}/versions/1/pages/0"), "", b"");
        assert_eq!((status, &page[1..4]), (200, &b"PNG"[..]));
    }
}

/// A page that is drawn without end, in next to no memory: forms that draw forms, each twenty times the next.
#[cfg(unix)]
fn draws_without_end() -> Vec<u8> {
    const FORMS: usize = 9;
    let mut out = pdf("/Resources << /XObject << /X 5 0 R >> >>", "", b"/X Do");
    out.truncate(out.windows(7).rposition(|w| w == b"trailer").unwrap());
    for form in 0..FORMS {
        let (next, draws) = match form + 1 {
            FORMS => (String::new(), "0 0 1 1 re f".to_owned()),
            _ => (format!("/Resources << /XObject << /X {} 0 R >> >>", form + 6), "/X Do ".repeat(20)),
        };
        write!(
            out,
            "{} 0 obj\n<< /Type /XObject /Subtype /Form /BBox [0 0 600 800] {next} /Length {} >>\nstream\n{draws}\n\
             endstream\nendobj\n",
            form + 5,
            draws.len()
        )
        .unwrap();
    }
    write!(out, "trailer\n<< /Root 1 0 R /Size {} >>\n%%EOF\n", FORMS + 5).unwrap();
    out
}

/// The processes a program started for its files.
#[cfg(unix)]
fn at_files(program: u32) -> Vec<u32> {
    let said = Command::new("ps").args(["-A", "-o", "pid=,ppid=,args="]).output().unwrap().stdout;
    let said = String::from_utf8_lossy(&said).into_owned();
    let of_program = said.lines().filter(|line| line.contains("--work-apart")).filter_map(|line| {
        let mut numbers = line.split_whitespace().map(|number| number.parse::<u32>());
        let (process, parent) = (numbers.next()?.ok()?, numbers.next()?.ok()?);
        (parent == program).then_some(process)
    });
    of_program.collect()
}

/// Whether a process still works; one that has ended and that nobody asked about yet does not.
#[cfg(unix)]
fn works(process: u32) -> bool {
    let said = Command::new("ps").args(["-o", "stat=", "-p", &process.to_string()]).output().unwrap().stdout;
    let said = String::from_utf8_lossy(&said).trim().to_owned();
    !said.is_empty() && !said.starts_with('Z')
}

#[cfg(unix)]
fn signal(name: &str, process: u32) {
    let _ = Command::new("kill").args([name, &process.to_string()]).stderr(Stdio::null()).status();
}

/// Leaves no process at a file behind, however the test ends.
#[cfg(unix)]
struct Cleared {
    program: u32,
    seen: Vec<u32>,
}

#[cfg(unix)]
impl Drop for Cleared {
    fn drop(&mut self) {
        // If the program is still there, it starts no other meanwhile.
        signal("-STOP", self.program);
        self.seen.extend(at_files(self.program));
        for process in self.seen.iter().filter(|process| works(**process)) {
            signal("-KILL", *process);
        }
    }
}

#[cfg(unix)]
#[test]
fn a_process_at_a_file_ends_with_the_program() {
    let mut served = Served::start();
    let mut cleared = Cleared { program: served.program.id(), seen: Vec::new() };
    served.add("endless.pdf", &draws_without_end());
    let start = Instant::now();
    while cleared.seen.is_empty() {
        assert!(start.elapsed() < Duration::from_secs(60), "a process is started for the file");
        std::thread::sleep(Duration::from_millis(50));
        cleared.seen = at_files(cleared.program);
    }
    // It has the whole file by then, and is at work on it.
    std::thread::sleep(Duration::from_secs(2));
    let process = cleared.seen[0];
    assert!(works(process), "the file takes without end");

    // At once, so that the program can tell nobody: SIGKILL.
    served.program.kill().unwrap();
    served.program.wait().unwrap();
    let start = Instant::now();
    while works(process) {
        assert!(start.elapsed() < Duration::from_secs(10), "it is still there");
        std::thread::sleep(Duration::from_millis(50));
    }
}
