// Purpose: 분석 설정의 기본값·유효 범위·자원 예산 검증.
// Pattern: Simple Module.
// Usage: 프로젝트 설정 로더와 분석기가 적용할 예산과 분석 지문을 확인한다.
// Related: crates/kodstar-core/src/application/workspace/config.rs, crates/kodstar-core/src/application/analysis/resources.rs.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

use crate::domain::diagnostics::{Error, Result};
use crate::domain::languages::Language;

const MIB: usize = 1024 * 1024;

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct Settings {
    pub exclude: Vec<String>,
    pub language_overrides: BTreeMap<String, Language>,
    pub jobs: usize,
    pub lock_timeout_ms: u64,
    pub memory_budget: usize,
    pub max_file_bytes: usize,
    pub fact_batch_bytes: usize,
    pub queue_bytes: usize,
    pub db_cache_bytes: usize,
    pub limit: usize,
    pub max_nodes: usize,
    pub cache_ttl_days: u64,
    pub cache_budget_bytes: u64,
    pub auto_gc_interval_seconds: u64,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            exclude: Vec::new(),
            language_overrides: BTreeMap::new(),
            jobs: 2,
            lock_timeout_ms: 5000,
            memory_budget: 256 * MIB,
            max_file_bytes: 10 * MIB,
            fact_batch_bytes: MIB,
            queue_bytes: 8 * MIB,
            db_cache_bytes: 8 * MIB,
            limit: 200,
            max_nodes: 100_000,
            cache_ttl_days: 30,
            cache_budget_bytes: 2 * 1024 * MIB as u64,
            auto_gc_interval_seconds: 24 * 60 * 60,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SettingsOverrides {
    pub jobs: Option<usize>,
    pub memory_budget: Option<usize>,
    pub max_file_bytes: Option<usize>,
}

impl Settings {
    // Keep the same parallel working set for ordinary files. Larger files
    // acquire a proportionally larger share of the same input pool.
    pub(crate) fn input_pool(&self) -> Result<usize> {
        let largest = self.input_bytes(self.max_file_bytes)?;
        let ordinary = self.input_bytes(self.max_file_bytes.min(2 * MIB))?;
        ordinary
            .checked_mul(self.jobs)
            .map(|n| n.max(largest))
            .ok_or_else(|| Error::argument("input budget overflow"))
    }

    pub(crate) fn input_bytes(&self, size: usize) -> Result<usize> {
        size.checked_mul(3)
            .and_then(|bytes| {
                self.fact_batch_bytes
                    .checked_mul(6)
                    .and_then(|staging| bytes.checked_add(staging))
            })
            .and_then(|bytes| bytes.checked_add(512 * 1024))
            .ok_or_else(|| Error::argument("input and fact staging budget overflow"))
    }
    pub(crate) fn validate(&self) -> Result<()> {
        if !(1..=3_600_000).contains(&self.lock_timeout_ms) {
            return Err(Error::argument("lock_timeout_ms must be 1..3600000"));
        }
        if !(1..=64).contains(&self.jobs) {
            return Err(Error::argument("jobs must be between 1 and 64"));
        }
        if self.max_file_bytes == 0
            || self.fact_batch_bytes == 0
            || self.queue_bytes == 0
            || self.db_cache_bytes < 1024
            || self.limit == 0
            || self.max_nodes == 0
        {
            return Err(Error::argument(
                "input, batch, queue, cache, and default query limits must be positive",
            ));
        }
        let controlled = self.controlled_bytes()?;
        if controlled > self.memory_budget {
            return Err(Error::argument(
                "memory_budget must cover worker inputs, queued facts, three analysis DB caches, inventory caches and storage buffers; AST/RSS are additional runtime costs",
            ));
        }
        if self.max_file_bytes > i32::MAX as usize || self.fact_batch_bytes > self.queue_bytes {
            return Err(Error::argument(
                "max_file_bytes must fit parser offsets and fact_batch_bytes must not exceed queue_bytes",
            ));
        }
        for pattern in self.exclude.iter().chain(self.language_overrides.keys()) {
            globset::Glob::new(pattern).map_err(|error| {
                Error::caused_by(format!("invalid path pattern {pattern:?}"), error)
            })?;
        }
        Ok(())
    }

    fn controlled_bytes(&self) -> Result<usize> {
        self.input_pool()?
            .checked_add(self.queue_bytes)
            .and_then(|bytes| bytes.checked_add(self.fact_batch_bytes))
            .and_then(|bytes| {
                self.db_cache_bytes
                    .checked_mul(3)
                    .and_then(|cache| bytes.checked_add(cache))
            })
            .and_then(|bytes| {
                bytes.checked_add(
                    crate::infrastructure::inventory::CACHE_BYTES
                        + crate::infrastructure::inventory::SNAPSHOT_CACHE_BYTES
                        + 512 * 1024,
                )
            })
            .ok_or_else(|| Error::argument("resource settings overflow the host address space"))
    }

    pub(crate) fn validate_stacks(&self) -> Result<()> {
        let stacks = self
            .jobs
            .checked_mul(crate::application::analysis::resources::GENERAL_STACK_BYTES)
            .ok_or_else(|| Error::argument("analysis stack reservation overflow"))?;
        self.memory_budget
            .checked_sub(self.controlled_bytes()?.saturating_add(stacks))
            .map(|_| ())
            .ok_or_else(|| {
                Error::argument("analysis memory budget must also cover the owned worker stacks")
            })
    }

    pub(crate) fn fingerprint(&self) -> Result<String> {
        let data = serde_json::to_vec(&(
            &self.exclude,
            &self.language_overrides,
            self.max_file_bytes,
            self.fact_batch_bytes,
        ))
        .map_err(|error| Error::caused_by("encode analysis configuration fingerprint", error))?;
        Ok(blake3::hash(&data).to_hex().to_string())
    }
}
