// Purpose: 임시 프로젝트와 소형 결과 수집의 테스트 수명.
// Pattern: Test Fixture.
// Usage: engine과 언어·혼합 입력 회귀 사례가 사용.
// Related: crates/kodstar-core/tests/engine.rs.

pub mod encoding;
pub mod legacy;
pub mod packed;
pub mod packed_mutations;
pub mod postings;
pub mod snapshot;

use std::fs;
use std::path::PathBuf;

use kodstar_core::*;

pub type TestResult = std::result::Result<(), Box<dyn std::error::Error>>;
pub struct Project {
    pub directory: PathBuf,
    pub root: PathBuf,
    pub engine: Engine,
    temporary: Option<tempfile::TempDir>,
}
impl Project {
    pub fn run(&self, command: Command) -> Result<Collected> {
        let mut sink = Collected::default();
        self.engine.execute(
            &self.options(),
            command,
            &Cancellation::default(),
            &mut sink,
        )?;
        Ok(sink)
    }

    pub fn history(&self, request: HistoryRequest) -> Result<Collected> {
        self.run(Command::History(request))
    }

    pub fn doctor(&self) -> Result<Collected> {
        self.run(Command::Status {
            doctor: true,
            refresh: Refresh::Metadata,
        })
    }

    pub fn cleanup(&self, request: CacheRequest) -> Result<Collected> {
        self.run(Command::Cache {
            request,
            refresh: Refresh::None,
        })
    }

    pub fn new() -> std::result::Result<Self, Box<dyn std::error::Error>> {
        let temporary = tempfile::Builder::new()
            .prefix("kodstar-core-test-")
            .tempdir()?;
        let directory = temporary.path().to_path_buf();
        let root = directory.join("project");
        fs::create_dir(&root)?;
        let engine = Engine::new(directory.join("cache"))?;
        Ok(Self {
            directory,
            root,
            engine,
            temporary: Some(temporary),
        })
    }
    pub fn write(&self, path: &str, source: &str) -> std::io::Result<()> {
        let target = self.root.join(path);
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::write(target, source)
    }
    pub fn options(&self) -> ProjectOptions {
        ProjectOptions::new(self.root.clone())
    }
    pub fn build(&self, full: bool) -> Result<InitReport> {
        self.engine.init(
            &self.options(),
            InitOptions {
                full,
                verify: true,
                path: None,
            },
            &Cancellation::default(),
            &mut |_| Ok(()),
        )
    }
    pub fn query(&self, query: Query) -> Result<Collected> {
        self.run(Command::Query(Box::new(QueryRequest {
            query,
            options: QueryOptions {
                refresh: Refresh::None,
                limit: Limit::Unlimited,
                ..QueryOptions::default()
            },
        })))
    }
}
impl Drop for Project {
    fn drop(&mut self) {
        if let Some(directory) = self.temporary.take()
            && let Err(error) = directory.close()
        {
            if std::thread::panicking() {
                eprintln!("test directory cleanup failed: {error}");
            } else {
                panic!("test directory cleanup failed: {error}");
            }
        }
    }
}
#[derive(Default, Debug)]
pub struct Collected {
    pub metadata: Option<QueryMetadata>,
    pub rows: Vec<QueryRow>,
    pub summary: Option<QuerySummary>,
}
impl QuerySink for Collected {
    fn begin(&mut self, metadata: &QueryMetadata) -> Result<()> {
        self.metadata = Some(metadata.clone());
        Ok(())
    }
    fn row(&mut self, row: &QueryRow) -> Result<()> {
        self.rows.push(row.clone());
        Ok(())
    }
    fn finish(&mut self, summary: &QuerySummary) -> Result<()> {
        self.summary = Some(summary.clone());
        Ok(())
    }
}
pub fn selector(file: &str, name: &str) -> Selector {
    Selector {
        file: PathBuf::from(file),
        name: name.into(),
        at: None,
    }
}
pub fn relationships(sink: &Collected) -> Vec<&Relationship> {
    sink.rows
        .iter()
        .filter_map(|row| {
            if let QueryRow::Relationship(row) = row {
                Some(row.as_ref())
            } else {
                None
            }
        })
        .collect()
}
