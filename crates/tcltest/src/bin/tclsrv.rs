//! The test server on the port, for `tools/tcltest/harness.tcl`: reads
//! requests on stdin, replies on stdout, and logs both to the file named
//! by the first argument (if any), as `tools/tcltest/server.c` does.

use std::io::{BufRead, BufReader, Read, Write};

use tcltest::{encode, Frame, Io};

struct Stdio {
    input: BufReader<std::io::Stdin>,
    log: Option<std::fs::File>,
}

impl Stdio {
    fn line(&mut self) -> Option<usize> {
        let mut s = String::new();
        if self.input.read_line(&mut s).ok()? == 0 {
            return None;
        }
        s.trim().parse().ok()
    }

    fn log(&mut self, dir: u8, f: &Frame) {
        if let Some(l) = self.log.as_mut() {
            let mut b = vec![dir];
            encode(f, &mut b);
            let _ = l.write_all(&b);
        }
    }
}

impl Io for Stdio {
    fn recv(&mut self) -> Option<Frame> {
        let n = self.line()?;
        let mut f = Vec::with_capacity(n);
        for _ in 0..n {
            let len = self.line()?;
            let mut b = vec![0u8; len];
            self.input.read_exact(&mut b).ok()?;
            f.push(b);
        }
        self.log(b'<', &f);
        Some(f)
    }

    fn send(&mut self, f: Frame) {
        let mut b = Vec::new();
        encode(&f, &mut b);
        let mut out = std::io::stdout().lock();
        let _ = out.write_all(&b);
        let _ = out.flush();
        self.log(b'>', &f);
    }
}

fn main() {
    let log = std::env::args()
        .nth(1)
        .and_then(|p| std::fs::File::create(p).ok());
    tcltest::serve(Box::new(Stdio {
        input: BufReader::new(std::io::stdin()),
        log,
    }));
}
