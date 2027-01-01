// Purpose: CLI 요청에 맞는 엔진 호출과 구조화된 결과 전달.
// Pattern: Composition Root.
// Usage: main이 파싱된 Invocation을 실행.
// Related: crates/kodstar-cli/src/invocation.rs, crates/kodstar-cli/src/output.rs, crates/kodstar-core/src/application/engine.rs.

use crate::invocation::Invocation;
use crate::output::Renderer;
use kodstar_core::{Command, Engine, QuerySummary, Result};
use std::io::{self, Write};
use std::process::ExitCode;

pub(crate) fn execute(invocation: Invocation, verbose: bool) -> Result<ExitCode> {
    match invocation {
        Invocation::Mcp(options) => crate::mcp::run(options),
        Invocation::Install => crate::installation::install::run(),
        Invocation::Uninstall { yes } => crate::installation::uninstall(yes),
        Invocation::Run {
            mut command,
            mut project,
            format,
            yes,
        } => {
            let stdout = io::stdout();
            let mut writer = io::BufWriter::with_capacity(64 * 1024, stdout.lock());
            let engine = Engine::from_environment()?;
            if let Command::Init(options) = &mut command {
                let target = engine.initialization_target(&project, options)?;
                if !target.initialized {
                    crate::confirmation::ask(
                        &format!(
                            "Create the KodStar index in {}/.kodstar/?",
                            target.root.display()
                        ),
                        yes,
                    )?;
                }
                project.root = Some(target.confirmed_root()?);
                options.path = None;
            }
            let _signals = crate::signals::SignalGuard::install()?;
            let cancel = crate::signals::cancellation();
            if let Some(format) = format {
                let mut sink = Renderer::new(writer, format, verbose);
                let summary = engine.execute(&project, command, &cancel, &mut sink)?;
                return Ok(ExitCode::from(exit_code(&summary)));
            }
            let mut printer = crate::output::progress::ProgressPrinter::new(verbose);
            let mut progress = |event: &kodstar_core::Progress| printer.update(event);
            let mut response =
                crate::agent::Sink::new(&mut command, crate::agent::MAX_ROWS, &mut progress);
            let outcome = engine.execute(&project, command, &cancel, &mut response);
            let body = match response.result(outcome) {
                Ok(body) => body,
                Err(error) => {
                    let _ = writeln!(io::stderr().lock(), "{}", crate::agent::failure(&error));
                    return Ok(ExitCode::from(error.kind.exit_code()));
                }
            };
            serde_json::to_writer(&mut writer, &body)
                .map_err(|e| kodstar_core::Error::caused_by("write JSON reply", e))?;
            writer
                .write_all(b"\n")
                .and_then(|()| writer.flush())
                .map_err(|e| kodstar_core::Error::caused_by("flush JSON reply", e))?;
            Ok(ExitCode::from(
                if body["complete"] == true && body["truncated"] == false {
                    0
                } else {
                    3
                },
            ))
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
