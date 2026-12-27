// Purpose: 취소 가능한 stdio 읽기와 64 KiB JSON 프레임 상한 적용.
// Pattern: Input Adapter.
// Usage: 세션 dispatcher만 stdin을 읽고 완성된 프레임을 소비.
// Related: crates/kodstar-cli/src/session/mod.rs, crates/kodstar-cli/src/signals.rs.

use kodstar_core::{Cancellation, Error, Result};
const MAX_FRAME: usize = 64 * 1024;
const CHUNK: usize = 8192;
pub(super) enum Frame<'a> {
    Data(&'a [u8]),
    TooLong,
}
pub(super) struct Input {
    buffer: Vec<u8>,
    start: usize,
    discarding: bool,
}
pub(crate) enum Read {
    Bytes(usize),
    Pending,
    Eof,
}

impl Input {
    pub(super) fn new() -> Self {
        Self {
            buffer: Vec::with_capacity(MAX_FRAME + 1 + CHUNK),
            start: 0,
            discarding: false,
        }
    }
    pub(super) fn next(&mut self, cancel: &Cancellation) -> Result<Option<Frame<'_>>> {
        let mut scanned = self.start;
        loop {
            super::check(cancel)?;
            if let Some(offset) = self.buffer[scanned..].iter().position(|&b| b == b'\n') {
                let end = scanned + offset;
                let start = self.start;
                self.start = end + 1;
                if self.discarding {
                    self.discarding = false;
                    scanned = self.start;
                    continue;
                }
                let frame = &self.buffer[start..end];
                let frame = frame.strip_suffix(b"\r").unwrap_or(frame);
                return Ok(Some(if frame.len() > MAX_FRAME {
                    Frame::TooLong
                } else {
                    Frame::Data(frame)
                }));
            }
            // Retain only the unfinished tail when another read is needed.
            if self.start != 0 {
                self.buffer.drain(..self.start);
                self.start = 0;
            }
            // CR may be the first byte of a split CRLF terminator.
            let pending_cr = self.buffer.len() == MAX_FRAME + 1 && self.buffer.ends_with(b"\r");
            if self.discarding || (self.buffer.len() > MAX_FRAME && !pending_cr) {
                self.buffer.clear();
                if !self.discarding {
                    self.discarding = true;
                    return Ok(Some(Frame::TooLong));
                }
            }
            scanned = self.buffer.len();
            let mut chunk = [0; CHUNK];
            match read(&mut chunk)? {
                Read::Bytes(count) => self.buffer.extend_from_slice(&chunk[..count]),
                Read::Pending => continue,
                Read::Eof => {
                    self.start = self.buffer.len();
                    return Ok(if self.buffer.is_empty() || self.discarding {
                        None
                    } else if self.buffer.len() > MAX_FRAME {
                        Some(Frame::TooLong)
                    } else {
                        Some(Frame::Data(&self.buffer))
                    });
                }
            }
        }
    }
}

#[cfg(unix)]
pub(crate) fn read(buffer: &mut [u8]) -> Result<Read> {
    use nix::{
        errno::Errno,
        poll::{PollFd, PollFlags, poll},
        unistd,
    };
    use std::os::fd::AsFd;
    let stdin = std::io::stdin();
    let mut descriptors = [PollFd::new(stdin.as_fd(), PollFlags::POLLIN)];
    match poll(&mut descriptors, 25u16) {
        Ok(0) | Err(Errno::EINTR) => return Ok(Read::Pending),
        Ok(_) => {}
        Err(error) => return Err(Error::caused_by("wait for session input", error)),
    }
    match unistd::read(stdin.as_fd(), buffer) {
        Ok(0) => Ok(Read::Eof),
        Ok(count) => Ok(Read::Bytes(count)),
        Err(Errno::EINTR | Errno::EAGAIN) => Ok(Read::Pending),
        Err(error) => Err(Error::caused_by("read session input", error)),
    }
}
