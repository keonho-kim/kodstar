// Purpose: 초기 분석 역조회 키를 고정 크기 묶음으로 정렬하고 파일·사전·사실 순으로 병합한다.
// Pattern: External Merge Sort.
// Usage: 조회 사전 생성기가 번호를 부여한 레코드를 넘기며 소비자가 순서대로 페이지를 기록한다.
// Related: crates/kodstar-core/src/infrastructure/index/dependencies/runs.rs, crates/kodstar-core/src/infrastructure/index/dependencies/runs/stream.rs.

use super::stream::Window;
use crate::domain::diagnostics::{Error, Result};
use std::{
    cmp::Reverse,
    collections::BinaryHeap,
    fs::File,
    io::{BufReader, BufWriter, Read, Write},
    sync::Arc,
};

const WORDS: usize = 128 * 1024;

pub(super) struct Sorted {
    buffer: Vec<u64>,
    output: Option<BufWriter<File>>,
    flushed: usize,
}

impl Sorted {
    pub(super) fn new(count: usize, capacity: usize) -> Option<Self> {
        // Sorted blocks are spilled. Only a block, the output buffer and
        // one buffered reader per run can be resident, not all postings.
        let required = if count > WORDS {
            WORDS + (64 << 10) / 8 + count.div_ceil(WORDS) * (1024 + 32)
        } else {
            count
        };
        if required > capacity {
            return None;
        }
        let mut buffer = Vec::new();
        buffer.try_reserve_exact(count.min(WORDS)).ok()?;
        if buffer.capacity() > capacity {
            return None;
        }
        // Decide on fallback before mutating the dictionary.
        let output = if count > WORDS {
            Some(BufWriter::with_capacity(
                64 << 10,
                tempfile::tempfile().ok()?,
            ))
        } else {
            None
        };
        Some(Self {
            buffer,
            output,
            flushed: 0,
        })
    }

    pub(super) fn len(&self) -> usize {
        self.flushed + self.buffer.len()
    }

    pub(super) fn push(&mut self, item: u64) -> Result<()> {
        // The last observation wins. Keep the tail in memory until the
        // first distinct key, even when that tail ends a full sorted run.
        if let Some(last) = self.buffer.last_mut()
            && *last >> 1 == item >> 1
        {
            *last = item;
            return Ok(());
        }
        if self.buffer.len() == WORDS {
            self.write()?
        }
        self.buffer.push(item);
        Ok(())
    }

    fn write(&mut self) -> Result<()> {
        self.buffer.sort_unstable();
        let writer = self
            .output
            .as_mut()
            .ok_or_else(|| Error::operation("missing posting spool"))?;
        for word in &self.buffer {
            writer
                .write_all(&word.to_le_bytes())
                .map_err(|e| Error::caused_by("write posting run", e))?;
        }
        self.flushed += self.buffer.len();
        self.buffer.clear();
        Ok(())
    }

    pub(super) fn finish(mut self) -> Result<Merge> {
        let mut merge = Merge::default();
        if self.flushed == 0 {
            self.buffer.sort_unstable();
            merge.memory = self.buffer.into_iter();
            return Ok(merge);
        }
        self.write()?;
        let output = self
            .output
            .ok_or_else(|| Error::operation("missing posting spool"))?;
        let file = Arc::new(
            output
                .into_inner()
                .map_err(|e| Error::caused_by("flush posting run", e.into_error()))?,
        );
        for start in (0..self.flushed).step_by(WORDS) {
            let view = Window {
                file: file.clone(),
                position: start as u64 * 8,
            };
            let mut reader = BufReader::new(view);
            let word = read_word(&mut reader)?;
            merge.heads.push(Reverse((word, merge.runs.len())));
            merge
                .runs
                .push((reader, (self.flushed - start).min(WORDS) - 1));
        }
        Ok(merge)
    }
}

#[derive(Default)]
pub(super) struct Merge {
    memory: std::vec::IntoIter<u64>,
    runs: Vec<(BufReader<Window>, usize)>,
    heads: BinaryHeap<Reverse<(u64, usize)>>,
}

impl Iterator for Merge {
    type Item = Result<u64>;
    fn next(&mut self) -> Option<Self::Item> {
        if let Some(word) = self.memory.next() {
            return Some(Ok(word));
        }
        let mut head = self.heads.peek_mut()?;
        let Reverse((word, index)) = *head;
        let (reader, left) = &mut self.runs[index];
        if *left == 0 {
            std::collections::binary_heap::PeekMut::pop(head);
        } else {
            match read_word(reader) {
                Ok(next) => *head = Reverse((next, index)),
                Err(e) => return Some(Err(e)),
            }
            *left -= 1;
        }
        Some(Ok(word))
    }
}

fn read_word(input: &mut BufReader<Window>) -> Result<u64> {
    let mut bytes = [0u8; 8];
    input
        .read_exact(&mut bytes)
        .map_err(|e| Error::caused_by("read posting run", e))?;
    Ok(u64::from_le_bytes(bytes))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn duplicate_on_a_run_boundary_replaces_the_previous_observation() -> Result<()> {
        let mut postings = Sorted::new(WORDS + 2, 2 * WORDS)
            .ok_or_else(|| Error::operation("allocate posting sort"))?;
        for key in (1..=WORDS as u64).rev() {
            postings.push(key * 2)?;
        }
        postings.push(3)?;
        postings.push(0)?;
        let mut sorted = postings.finish()?;
        assert_eq!(sorted.next().transpose()?, Some(0));
        assert_eq!(sorted.next().transpose()?, Some(3));
        for key in 2..=WORDS as u64 {
            assert_eq!(sorted.next().transpose()?, Some(key * 2))
        }
        assert!(sorted.next().is_none());
        Ok(())
    }
}
