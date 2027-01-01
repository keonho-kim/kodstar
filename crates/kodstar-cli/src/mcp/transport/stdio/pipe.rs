// Purpose: MCP 표준 입출력의 취소와 시간 제한, 파일 기술자 플래그 복원.
// Pattern: Resource Guard.
// Usage: stdio 런타임의 두 blocking 작업이 파이프를 읽고 쓴다.
// Related: crates/kodstar-cli/src/mcp/transport/stdio.rs.

use kodstar_core::{Cancellation, Error, ErrorKind, Result};
use nix::{
    errno::Errno,
    fcntl::{FcntlArg, OFlag, fcntl},
    poll::{PollFd, PollFlags, poll},
    unistd,
};
use std::{os::fd::AsFd, time::Instant};
pub(super) enum Read {
    Bytes(usize),
    Pending,
    Eof,
}

pub(super) fn read(buffer: &mut [u8]) -> Result<Read> {
    let stdin = std::io::stdin();
    let mut descriptors = [PollFd::new(stdin.as_fd(), PollFlags::POLLIN)];
    match poll(&mut descriptors, 25u16) {
        Ok(0) | Err(Errno::EINTR) => return Ok(Read::Pending),
        Ok(_) => {}
        Err(error) => return Err(Error::caused_by("wait for MCP input", error)),
    }
    match unistd::read(stdin.as_fd(), buffer) {
        Ok(0) => Ok(Read::Eof),
        Ok(count) => Ok(Read::Bytes(count)),
        Err(Errno::EINTR | Errno::EAGAIN) => Ok(Read::Pending),
        Err(error) => Err(Error::caused_by("read MCP input", error)),
    }
}
pub(super) struct Writer<F: AsFd> {
    file: F,
    previous: OFlag,
}
impl<F: AsFd> Writer<F> {
    pub(super) fn new(file: F) -> Result<Self> {
        let previous = OFlag::from_bits_truncate(
            fcntl(file.as_fd(), FcntlArg::F_GETFL)
                .map_err(|e| Error::caused_by("read MCP output flags", e))?,
        );
        fcntl(
            file.as_fd(),
            FcntlArg::F_SETFL(previous | OFlag::O_NONBLOCK),
        )
        .map_err(|e| Error::caused_by("make MCP output cancellable", e))?;
        Ok(Self { file, previous })
    }

    pub(super) fn send(
        &self,
        bytes: &[u8],
        cancel: &Cancellation,
        deadline: Instant,
    ) -> Result<()> {
        let mut at = 0;
        while at < bytes.len() {
            if cancel.is_cancelled() || Instant::now() >= deadline {
                return Err(Error::new(
                    ErrorKind::Cancelled,
                    "MCP output stopped or timed out",
                ));
            }
            match unistd::write(self.file.as_fd(), &bytes[at..]) {
                Ok(0) => return Err(Error::new(ErrorKind::Operation, "MCP output closed")),
                Ok(written) => at += written,
                Err(Errno::EINTR) => continue,
                Err(Errno::EAGAIN) => {
                    let mut descriptors = [PollFd::new(self.file.as_fd(), PollFlags::POLLOUT)];
                    match poll(&mut descriptors, 25u16) {
                        Ok(_) | Err(Errno::EINTR) => {}
                        Err(error) => {
                            return Err(Error::caused_by("wait for MCP output", error));
                        }
                    }
                }
                Err(error) => return Err(Error::caused_by("write MCP output", error)),
            }
        }
        Ok(())
    }
}
impl<F: AsFd> Drop for Writer<F> {
    fn drop(&mut self) {
        let _ = fcntl(self.file.as_fd(), FcntlArg::F_SETFL(self.previous));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn output_flags_are_restored_when_the_transport_scope_ends() -> Result<()> {
        let (_read, write) = unistd::pipe().map_err(|e| Error::caused_by("test pipe", e))?;
        let previous = fcntl(write.as_fd(), FcntlArg::F_GETFL)
            .map_err(|e| Error::caused_by("read test flags", e))?;
        {
            let _writer = Writer::new(write.as_fd())?;
            let active = fcntl(write.as_fd(), FcntlArg::F_GETFL)
                .map_err(|e| Error::caused_by("read active flags", e))?;
            assert!(OFlag::from_bits_truncate(active).contains(OFlag::O_NONBLOCK));
        }
        assert_eq!(
            fcntl(write.as_fd(), FcntlArg::F_GETFL)
                .map_err(|e| Error::caused_by("read restored flags", e))?,
            previous
        );
        Ok(())
    }
}
