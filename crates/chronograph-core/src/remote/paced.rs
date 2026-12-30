//! Connections on which neither side waits without end for the other.

use std::io::{self, Read, Write};
use std::net::TcpStream;
use std::thread;
use std::time::{Duration, Instant};

use crate::cancel;

/// Bytes per second that the other side of a connection must keep up (see [`Paced`]).
const MIN_RATE: u32 = 1024;
/// How long a thread that a token may stop waits for something without a look at it.
pub(super) const PAUSE: Duration = Duration::from_millis(20);

/// A connection that gives up on a peer that stalls. A timeout for each read or write alone would
/// let a peer that moves one byte at a time keep its partner busy without end. So a waiting time
/// is granted for all of them together, and every [`MIN_RATE`] bytes moved earn a second of it
/// back: moving `n` bytes takes at most the waiting time and `n / MIN_RATE` seconds.
///
/// On a thread that a token may stop ([`crate::cancel`]), it asks the socket again and again
/// instead of blocking: a timeout in the middle of a wait could leave a Windows socket in an
/// undefined state.
pub(super) struct Paced<'a> {
    stream: &'a TcpStream,
    /// The waiting time granted, which what is left never exceeds.
    wait: Duration,
    /// Whether bytes earn time; without it, everything has to be over within `wait`.
    earns: bool,
    /// When the peer is given up (`None`: later than an `Instant` can tell).
    deadline: Option<Instant>,
}

impl<'a> Paced<'a> {
    pub(super) fn new(stream: &'a TcpStream, wait: Duration) -> Paced<'a> {
        let mut paced = Paced {
            stream,
            wait,
            earns: true,
            deadline: None,
        };
        paced.grant(wait, true);
        paced
    }

    /// Grants a new waiting time from now on.
    pub(super) fn grant(&mut self, wait: Duration, earns: bool) {
        self.wait = wait;
        self.earns = earns;
        self.deadline = Instant::now().checked_add(wait);
    }

    /// How long the next read or write may take.
    fn left(&self) -> io::Result<Duration> {
        let left = self.deadline.map_or(self.wait, |deadline| {
            deadline.saturating_duration_since(Instant::now())
        });
        if left.is_zero() {
            Err(too_slow())
        } else {
            Ok(left)
        }
    }

    /// Calls `f`, which reads from the socket or writes to it, until the socket is ready for that.
    fn when_ready(&self, mut f: impl FnMut() -> io::Result<usize>) -> io::Result<usize> {
        self.stream.set_nonblocking(true)?;
        let begin = Instant::now();
        let outcome = loop {
            match f() {
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => {}
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                done => break done,
            }
            let left = match self.left() {
                Ok(left) => left,
                Err(e) => break Err(e),
            };
            cancel::check();
            // A tenth of the wait at most is due to these pauses.
            let pause = (begin.elapsed() / 10).max(Duration::from_micros(50));
            thread::sleep(pause.min(PAUSE).min(left));
        };
        self.stream.set_nonblocking(false)?;
        outcome
    }

    fn moved(&mut self, bytes: usize) {
        if self.earns {
            let earned = Duration::from_secs(bytes as u64) / MIN_RATE;
            let full = Instant::now().checked_add(self.wait);
            self.deadline = self
                .deadline
                .and_then(|deadline| deadline.checked_add(earned))
                .zip(full)
                .map(|(deadline, full)| deadline.min(full));
        }
    }
}

fn too_slow() -> io::Error {
    io::Error::new(
        io::ErrorKind::TimedOut,
        "timed out: the other side stalls or is too slow",
    )
}

/// Platforms report an expired socket timeout in two ways.
fn in_time(result: io::Result<usize>) -> io::Result<usize> {
    result.map_err(|e| match e.kind() {
        io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut => too_slow(),
        _ => e,
    })
}

/// macOS refuses options (`EINVAL`) for a connection that the other side has reset. The read or write
/// that they are for would have said so. (`set_nonblocking` sets no such option and works in every
/// state.)
pub(super) fn unless_reset(option: io::Result<()>) -> io::Result<()> {
    option.map_err(|e| match e.kind() {
        io::ErrorKind::InvalidInput => io::ErrorKind::ConnectionReset.into(),
        _ => e,
    })
}

impl Read for Paced<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let left = self.left()?;
        let mut stream = self.stream;
        let bytes = if cancel::watched() {
            self.when_ready(|| stream.read(buf))?
        } else {
            unless_reset(stream.set_read_timeout(Some(left)))?;
            in_time(stream.read(buf))?
        };
        self.moved(bytes);
        Ok(bytes)
    }
}

impl Write for Paced<'_> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let left = self.left()?;
        // Not more at once than the slowest peer allowed takes in the time left.
        let most = left.as_secs().clamp(1, 64) as usize * MIN_RATE as usize;
        let buf = &buf[..buf.len().min(most)];
        let mut stream = self.stream;
        let bytes = if cancel::watched() {
            self.when_ready(|| stream.write(buf))?
        } else {
            unless_reset(stream.set_write_timeout(Some(left)))?;
            in_time(stream.write(buf))?
        };
        self.moved(bytes);
        Ok(bytes)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// Whether data (or the end of the stream) arrives on `stream` within `wait`. Polls without
/// consuming anything; a read timeout could leave a Windows socket in an undefined state.
pub(super) fn readable_within(stream: &TcpStream, wait: Duration) -> io::Result<bool> {
    stream.set_nonblocking(true)?;
    let start = Instant::now();
    let mut probe = [0u8; 1];
    let outcome = loop {
        match stream.peek(&mut probe) {
            Ok(_) => break Ok(true),
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                if start.elapsed() >= wait {
                    break Ok(false);
                }
                cancel::check();
                thread::sleep(Duration::from_millis(2));
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => break Err(e),
        }
    };
    stream.set_nonblocking(false)?;
    outcome
}
