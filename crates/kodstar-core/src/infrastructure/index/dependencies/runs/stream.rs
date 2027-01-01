// Purpose: 임시 정렬 묶음을 작업자별 익명 파일에 기록하고 구간별로 읽는다.
// Pattern: Sequential Reader and Writer.
// Usage: Runs가 각 구간의 첫 레코드만 병합 힙에 유지한다.
// Related: crates/kodstar-core/src/infrastructure/index/dependencies/runs.rs.

use super::Initial;
use crate::domain::{
    cancellation::Cancellation,
    diagnostics::{Error, Result},
};
use smol_str::SmolStr;
use std::{
    fs::File,
    io::{self, BufReader, BufWriter, Read, Write},
    os::unix::fs::FileExt,
    sync::Arc,
};

pub(super) const KEY: usize = 8192;
const KIND: usize = 22;

// Field order defines the merge order. For repeated facts the later
// stream has the last observation, regardless of the found bit.
#[derive(Default, Eq, Ord, PartialEq, PartialOrd)]
pub(super) struct Head {
    pub kind: SmolStr,
    pub bytes: Vec<u8>,
    pub fact: u32,
    pub slot: usize,
    pub file: u32,
    pub found: bool,
}

impl Head {
    pub(super) fn key(&self) -> Result<&str> {
        std::str::from_utf8(&self.bytes).map_err(|e| Error::caused_by("decode lookup run key", e))
    }
}

pub(super) struct Store {
    file: Arc<File>,
    end: u64,
}

pub(super) struct Run {
    file: Arc<File>,
    start: u64,
    pub(super) count: usize,
}

impl Store {
    pub(super) fn new() -> Option<Self> {
        Some(Self {
            file: Arc::new(tempfile::tempfile().ok()?),
            end: 0,
        })
    }

    pub(super) fn write(
        &mut self,
        batch: &mut Initial,
        cancel: &Cancellation,
    ) -> Result<Option<Run>> {
        let mut output = BufWriter::with_capacity(64 << 10, self.file.as_ref());
        let start = self.end;
        let count = batch.sorted(|file, fact, kind, key, found| {
            cancel.check()?;
            let mut row = [0u8; 12];
            row[0] = kind.len() as u8;
            row[1] = u8::from(found);
            row[2..4].copy_from_slice(&(key.len() as u16).to_le_bytes());
            row[4..8].copy_from_slice(&fact.to_le_bytes());
            row[8..12].copy_from_slice(&file.to_le_bytes());
            for part in [&row[..], kind.as_bytes(), key.as_bytes()] {
                output
                    .write_all(part)
                    .map_err(|e| Error::caused_by("write lookup run", e))?;
                self.end += part.len() as u64;
            }
            Ok(())
        })?;
        output
            .flush()
            .map_err(|e| Error::caused_by("flush lookup run", e))?;
        Ok((count > 0).then(|| Run {
            file: self.file.clone(),
            start,
            count,
        }))
    }
}

// Positional reads never move the append offset of another run on the same file.
pub(super) struct Window {
    pub(super) file: Arc<File>,
    pub(super) position: u64,
}

impl Read for Window {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.file.read_at(buf, self.position)?;
        self.position += n as u64;
        Ok(n)
    }
}
pub(super) struct Reader {
    input: BufReader<Window>,
    left: usize,
}
impl Run {
    pub(super) fn reader(self, concurrent: usize) -> Reader {
        // Share at most 1 MiB of sequential read buffers across a merge.
        let capacity = (8192).min((1 << 20) / concurrent.max(1));
        Reader {
            input: BufReader::with_capacity(
                capacity,
                Window {
                    file: self.file,
                    position: self.start,
                },
            ),
            left: self.count,
        }
    }
}
impl Reader {
    pub(super) fn advance(&mut self, head: &mut Head) -> Result<bool> {
        if self.left == 0 {
            return Ok(false);
        }
        let mut read = |dst: &mut [u8]| {
            self.input
                .read_exact(dst)
                .map_err(|e| Error::caused_by("read lookup run", e))
        };
        let mut row = [0u8; 12];
        read(&mut row)?;
        let n = usize::from(row[0]);
        let size = usize::from(u16::from_le_bytes([row[2], row[3]]));
        if n > KIND || size > KEY || row[1] > 1 {
            return Err(Error::operation("invalid lookup run record"));
        }
        let mut kind = [0; KIND];
        let kind = &mut kind[..n];
        read(kind)?;
        head.kind = std::str::from_utf8(kind)
            .map_err(|e| Error::caused_by("decode lookup run kind", e))?
            .into();
        head.bytes.resize(size, 0);
        read(&mut head.bytes)?;
        head.fact = u32::from_le_bytes([row[4], row[5], row[6], row[7]]);
        head.file = u32::from_le_bytes([row[8], row[9], row[10], row[11]]);
        head.found = row[1] != 0;
        self.left -= 1;
        Ok(true)
    }
}
