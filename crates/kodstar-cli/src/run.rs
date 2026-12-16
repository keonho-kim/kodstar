// Purpose: CLI 요청에 맞는 엔진 호출과 구조화된 결과 전달.
// Pattern: Composition Root.
// Usage: main이 파싱된 Invocation을 실행.
// Related: crates/kodstar-cli/src/invocation.rs, crates/kodstar-cli/src/output.rs, crates/kodstar-core/src/application/engine.rs.

use crate::invocation::Invocation;
use crate::output::Renderer;
use kodstar_core::{Command, Engine, QuerySummary, Result};
use std::io;
use std::process::ExitCode;

pub(crate) fn execute(invocation: Invocation, verbose: bool) -> Result<ExitCode> {
    match invocation {
        Invocation::Mcp(options) => crate::mcp::run(options),
        Invocation::Install => crate::installation::install::run(),
        Invocation::Uninstall { yes } => crate::installation::uninstall(yes),
        Invocation::Serve => {
            let _lease =
                Engine::from_environment()?.hold_local_data(&crate::signals::cancellation())?;
            let _signals = crate::signals::SignalGuard::install()?;
            crate::session::run(&crate::signals::cancellation())?;
            Ok(ExitCode::SUCCESS)
        }
        Invocation::Run {
            mut command,
            mut project,
            format,
            yes,
        } => {
            let stdout = io::stdout();
            let writer = io::BufWriter::with_capacity(64 * 1024, stdout.lock());
            let mut sink = Renderer::new(writer, format, verbose);
            let engine = Engine::from_environment()?;
            if let Command::Init(options) = &mut command {
                let target = engine.initialization_target(&project, options)?;
                if !target.initialized {
                    crate::confirmation::ask(
                        &format!(
                            "Initialize KodStar in {}? Source changes will be stored in this project's .kodstar history.",
                            target.root.display()
                        ),
                        yes,
                    )?;
                }
                project.root = Some(target.root.clone());
                options.path = Some(target.root);
            }
            let _signals = crate::signals::SignalGuard::install()?;
            let cancel = crate::signals::cancellation();
            let summary = engine.execute(&project, command, &cancel, &mut sink)?;
            Ok(ExitCode::from(exit_code(&summary)))
        }
    }
}

pub(crate) fn exit_code(summary: &QuerySummary) -> u8 {
    if summary.complete && !summary.truncated {
        0
    } else {
        3
    }
}
