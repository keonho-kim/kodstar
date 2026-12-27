// Purpose: 고정 header 표본의 dictionary 학습과 전체 자산의 순압축 이득 선택.
// Pattern: Resource Compiler.
// Usage: headers가 제한된 표본으로 생성하고 원문별 frame을 전달.
// Related: crates/kodstar-clang/build/headers.rs, crates/kodstar-clang/src/headers.rs.

use std::{io::Read, path::PathBuf};

type Failure = Box<dyn std::error::Error>;

pub(super) struct Compression {
    dictionary: Vec<u8>,
    independent: zstd::bulk::Compressor<'static>,
    encoder: zstd::bulk::Compressor<'static>,
    frames: Vec<Frame>,
    independent_bytes: usize,
    dictionary_bytes: usize,
}

struct Frame {
    plain: Box<[u8]>,
    smaller: Option<Box<[u8]>>,
}

impl Compression {
    pub fn new(files: &[(String, PathBuf)]) -> Result<Self, Failure> {
        let sample_bytes = (16 * 1024 * 1024 / files.len().max(1)).min(4096);
        let mut samples = Vec::new();
        for (_, path) in files {
            let mut sample = Vec::new();
            std::fs::File::open(path)?
                .take(sample_bytes as u64)
                .read_to_end(&mut sample)?;
            if !sample.is_empty() {
                samples.push(sample);
            }
        }
        let dictionary = zstd::dict::from_samples(&samples, 32768)?;
        Ok(Self {
            independent: zstd::bulk::Compressor::new(9)?,
            encoder: zstd::bulk::Compressor::with_dictionary(9, &dictionary)?,
            dictionary,
            frames: Vec::new(),
            independent_bytes: 0,
            dictionary_bytes: 0,
        })
    }

    pub fn push(&mut self, source: &[u8]) -> Result<(), Failure> {
        let plain = self.independent.compress(source)?.into_boxed_slice();
        let trained = self.encoder.compress(source)?;
        self.independent_bytes += plain.len();
        self.dictionary_bytes += plain.len().min(trained.len());
        // A larger dictionary frame can never win, even if other headers benefit.
        let smaller = (trained.len() < plain.len()).then(|| trained.into_boxed_slice());
        self.frames.push(Frame { plain, smaller });
        Ok(())
    }

    pub fn finish(self) -> (Vec<u8>, Vec<Box<[u8]>>) {
        let trained = self.dictionary_bytes + self.dictionary.len() < self.independent_bytes;
        let frames = self
            .frames
            .into_iter()
            .map(|frame| {
                if trained {
                    frame.smaller.unwrap_or(frame.plain)
                } else {
                    frame.plain
                }
            })
            .collect();
        (if trained { self.dictionary } else { Vec::new() }, frames)
    }
}
