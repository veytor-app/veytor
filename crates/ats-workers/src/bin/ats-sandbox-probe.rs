//! Test only: an extraction child that does what its input asks, from inside the boundary, so
//! the integration tests can show what the boundary stops.

use std::io::Write as _;
use std::os::fd::BorrowedFd;
use std::os::unix::net::UnixStream;

fn main() {
    use ats_workers::extraction::{Format, answer};
    let format = match std::env::args().nth(1).as_deref() {
        Some("pdf") => Some(Format::Pdf),
        Some("docx") => Some(Format::Docx),
        _ => None,
    };
    if let Some(format) = format {
        ats_workers::extraction::child_main(move |input| answer(format, input));
    }
    // As a host with a lower processor limit than the sandbox's own would start it.
    if std::env::args().nth(1).as_deref() == Some("short-cpu") {
        let limit = rustix::process::Rlimit {
            current: Some(1),
            maximum: Some(1),
        };
        if rustix::process::setrlimit(rustix::process::Resource::Cpu, limit).is_err() {
            std::process::exit(1);
        }
    }
    ats_workers::extraction::child_main(|input| {
        let input = String::from_utf8_lossy(input);
        let (command, argument) = input.split_once(' ').unwrap_or((input.as_ref(), ""));
        let outcome = |ok: bool| if ok { "allowed" } else { "denied" }.to_owned();
        match command {
            "echo" => argument.to_owned(),
            "environment" => std::env::vars_os().count().to_string(),
            "read" => outcome(std::fs::read(argument).is_ok()),
            "metadata" => outcome(std::fs::metadata(argument).is_ok()),
            "write" => outcome(std::fs::File::create(argument).is_ok()),
            "connect" => outcome(UnixStream::connect(argument).is_ok()),
            "tcp" => outcome(std::net::TcpStream::connect(argument).is_ok()),
            "spawn" => outcome(std::process::Command::new("/bin/true").status().is_ok()),
            "thread" => outcome(std::thread::Builder::new().spawn(|| ()).is_ok()),
            "descriptor" => {
                let descriptor = argument.parse().unwrap_or(-1);
                // SAFETY: only used to ask the kernel whether the number is open.
                let descriptor = unsafe { BorrowedFd::borrow_raw(descriptor) };
                outcome(rustix::io::read(descriptor, &mut [0_u8; 1]).is_ok())
            }
            "allocate" => {
                let bytes = vec![1_u8; argument.parse().unwrap_or(0)];
                std::hint::black_box(bytes).len().to_string()
            }
            "announce-and-spin" => {
                let _ = std::io::stdout()
                    .write_all(b"ready")
                    .and_then(|()| std::io::stdout().flush());
                loop {
                    std::hint::spin_loop();
                }
            }
            "spin" => loop {
                std::hint::spin_loop();
            },
            "flood" => loop {
                if std::io::stdout().write_all(&[b'x'; 65536]).is_err() {
                    break String::new();
                }
            },
            "crash" => {
                let _ = std::io::stdout().write_all(b"partial");
                panic!("crash");
            }
            _ => String::new(),
        }
        .into_bytes()
    })
}
