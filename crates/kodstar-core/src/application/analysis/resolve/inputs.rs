// Purpose: 저장된 참조 형식을 구분해 언어·템플릿·경로 해석에 전달한다.
// Pattern: Simple Module.
// Usage: 저장된 fact를 해석할 때 Lookup이 marker를 전달.
// Related: crates/kodstar-core/src/application/analysis/resolve/mod.rs, crates/kodstar-core/src/infrastructure/formats/auxiliary/mod.rs.

use crate::application::analysis::resolve::{FileContext, Lookup};
use crate::domain::diagnostics::Result;
use crate::domain::languages::Language;
mod files;
mod templates;

pub(super) enum Disposition {
    Unhandled,
    Handled,
    Discarded,
}

impl Lookup<'_, '_> {
    pub(super) fn input(
        &mut self,
        context: &FileContext,
        expression: &str,
        scope: u32,
        position: usize,
    ) -> Result<Disposition> {
        if let Some(result) = self.http_input(context, expression)? {
            return Ok(result);
        }
        if matches!(context.language, Language::C | Language::Cpp)
            && let Some(result) = self.native_macro_input(context, expression, position)?
        {
            return Ok(result);
        }
        if let Some(result) = self.ejs_input(context, expression)? {
            return Ok(result);
        }
        if context.language == Language::Php && self.php_import_reference(context, expression)? {
            return Ok(Disposition::Handled);
        }
        if !expression.starts_with('@') {
            return Ok(Disposition::Unhandled);
        }
        let Some((kind, payload)) = expression.split_once(':') else {
            return Ok(Disposition::Unhandled);
        };
        match kind {
            "@lisp-symbol" if context.language == Language::CommonLisp => {
                self.expression(context, scope, position, payload, 0)?;
            }
            "@ruby-mixin" => {
                if let Some((_, name)) = payload.split_once('#') {
                    self.type_expression(context, scope, position, name, 0)?;
                }
            }
            "@lisp-package" => self.lisp_package_reference(context, payload)?,
            "@property" => self.python_property(context, payload)?,
            "@impl" => self.trait_implementation(context, scope, position, payload)?,
            "@require" => {
                if self.binding(context, scope, position, "require")?.is_none() {
                    let (module, name) = payload
                        .split_once('#')
                        .map_or((payload, None), |(m, n)| (m, Some(n)));
                    self.module(context, scope, module, name, 0)?;
                } else {
                    self.reason = Some("lexical binding shadows CommonJS require");
                }
            }
            "@local" => {
                if let Ok(local) = payload.parse::<u32>() {
                    if let Some(work) = &mut self.ram {
                        if let Some(id) = work.catalog.local(context.id, local) {
                            work.add(id)?;
                        }
                    } else if let Some(data) = self.prepared.lexical.borrow().for_file(context.id) {
                        self.local_candidate(data, local)?;
                    } else {
                        self.connection.cached_execute("INSERT OR IGNORE INTO resolution_candidates SELECT id FROM symbols_rows WHERE file_id=?1 AND local_id=?2", rusqlite::params![context.id,local])?;
                    }
                    self.rule = "syntax_containment";
                }
            }
            _ if self.template_input(context, scope, position, kind, payload)? => {}
            _ if self.file_input(context, kind, payload)? => {}
            _ => return Ok(Disposition::Unhandled),
        }
        Ok(Disposition::Handled)
    }
}
