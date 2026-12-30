//! Connections on which neither side waits without end for the other.

use std::io::{self, BufRead, BufReader, Read, Write};
use std::thread;
use std::time::{Duration, Instant};

use super::connect::Connection;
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
/// On a thread that a token may stop ([`crate::cancel`]), it asks the connection again and again
/// instead of blocking: a timeout in the middle of a wait could leave a Windows socket in an
/// undefined state.
pub(super) struct Paced<C> {
    connection: C,
    /// The waiting time granted, which what is left never exceeds.
    wait: Duration,
    /// Whether bytes earn time; without it, everything has to be over within `wait`.
    earns: bool,
    /// Whether reads ask again and again on every thread.
    polls: bool,
    /// When the peer is given up (`None`: later than an `Instant` can tell).
    deadline: Option<Instant>,
}

impl<C: Connection> Paced<C> {
    pub(super) fn new(connection: C, wait: Duration) -> Paced<C> {
        let mut paced = Paced {
            connection,
            wait,
            earns: true,
            polls: false,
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

    /// Calls `f`, which reads from the connection or writes to it, until the connection is ready for
    /// that.
    fn when_ready(&mut self, mut f: impl FnMut(&mut C) -> io::Result<usize>) -> io::Result<usize> {
        self.connection.set_wait(Duration::ZERO)?;
        let begin = Instant::now();
        loop {
            match f(&mut self.connection) {
                Err(e) if is_early(&e) => {}
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                done => return done,
            }
            let left = self.left()?;
            cancel::check();
            // A tenth of the wait at most is due to these pauses.
            let pause = (begin.elapsed() / 10).max(Duration::from_micros(50));
            thread::sleep(pause.min(PAUSE).min(left));
        }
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

/// Why a connection was given up that had been open.
pub(super) const TOO_SLOW: &str = "timed out: the other side stalls or is too slow";

fn too_slow() -> io::Error {
    io::Error::new(io::ErrorKind::TimedOut, TOO_SLOW)
}

/// Platforms report an expired socket timeout in two ways.
fn in_time(result: io::Result<usize>) -> io::Result<usize> {
    result.map_err(|e| if is_early(&e) { too_slow() } else { e })
}

fn is_early(e: &io::Error) -> bool {
    matches!(
        e.kind(),
        io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
    )
}

impl<C: Connection> Read for Paced<C> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let left = self.left()?;
        let bytes = if self.polls || cancel::watched() {
            self.when_ready(|connection| connection.read(buf))?
        } else {
            self.connection.set_wait(left)?;
            in_time(self.connection.read(buf))?
        };
        self.moved(bytes);
        Ok(bytes)
    }
}

impl<C: Connection> Write for Paced<C> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let left = self.left()?;
        // Not more at once than the slowest peer allowed takes in the time left.
        let most = left.as_secs().clamp(1, 64) as usize * MIN_RATE as usize;
        let buf = &buf[..buf.len().min(most)];
        let bytes = if cancel::watched() {
            self.when_ready(|connection| connection.write(buf))?
        } else {
            self.connection.set_wait(left)?;
            in_time(self.connection.write(buf))?
        };
        self.moved(bytes);
        Ok(bytes)
    }

    fn flush(&mut self) -> io::Result<()> {
        let left = self.left()?;
        if cancel::watched() {
            self.when_ready(|connection| connection.flush().map(|()| 0))?;
        } else {
            self.connection.set_wait(left)?;
            in_time(self.connection.flush().map(|()| 0))?;
        }
        Ok(())
    }
}

/// Whether data (or the end of the stream) arrives on `reader` within `wait`, which keeps it for the
/// next read. The reader needs a new waiting time afterwards.
pub(super) fn readable_within<C: Connection>(
    reader: &mut BufReader<Paced<C>>,
    wait: Duration,
) -> io::Result<bool> {
    if !reader.buffer().is_empty() {
        return Ok(true);
    }
    reader.get_mut().grant(wait, false);
    // It is normal that nothing comes, and the connection goes on. So it is asked again and again on
    // every thread (see [`Paced`]).
    reader.get_mut().polls = true;
    let outcome = reader.fill_buf().map(drop);
    reader.get_mut().polls = false;
    match outcome {
        Ok(()) => Ok(true),
        Err(e) if e.kind() == io::ErrorKind::TimedOut => Ok(false),
        Err(e) => Err(e),
    }
}
