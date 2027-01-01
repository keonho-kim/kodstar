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
        if context.language==Language::Erlang && expression.ends_with('!')
            && self.connection.cached_execute(
                "INSERT OR IGNORE INTO resolution_candidates SELECT target FROM erl_links WHERE fact=?1",
                [self.fact],
            )?>0
        {
            self.rule = "erlang_clause_prefix";
            self.candidate_only = true;
            self.reason = Some("clause form and arity match, selection depends on preprocessing");
            return Ok(Disposition::Handled);
        }
        if self.relation == "calls"
            && expression.starts_with('@')
            && let Some((kind, expr)) = expression.split_once(':')
        {
            match kind {
                "@injected" | "@implicit" => {
                    let mut parts = expr.splitn(3, '#');
                    if let (Some(field), Some(member), Some(key)) =
                        (parts.next(), parts.next(), parts.next())
                    {
                        if kind == "@implicit"
                            && self
                                .binding(context, scope, position, field)?
                                .is_some_and(|b| b.kind != "field")
                        {
                            self.expression(
                                context,
                                scope,
                                position,
                                &format!("{field}.{member}"),
                                0,
                            )?;
                        } else {
                            self.provider(context, key, Some(member))?;
                            if matches!(context.language, Language::Java | Language::CSharp)
                                && !self.has_candidates()?
                                && !self.candidate_only
                                && self.rule != "injected_member"
                            {
                                let prefix = if kind == "@implicit" { "" } else { "this." };
                                self.expression(
                                    context,
                                    scope,
                                    position,
                                    &format!("{prefix}{field}.{member}"),
                                    0,
                                )?;
                            }
                        }
                        return Ok(Disposition::Handled);
                    }
                }
                "@getattr" | "@reflect" | "@computed" => {
                    let (site, target) = if kind == "@getattr" {
                        let Some((delta, callee)) = expr.split_once(':') else {
                            return Ok(Disposition::Discarded);
                        };
                        let Some(bound) = delta
                            .parse::<usize>()
                            .ok()
                            .and_then(|d| position.checked_sub(d))
                        else {
                            return Ok(Disposition::Discarded);
                        };
                        if !self.builtin_getattr(context, scope, bound)? {
                            return Ok(Disposition::Discarded);
                        }
                        (bound, callee)
                    } else {
                        if kind == "@reflect"
                            && self.binding(context, scope, position, "Reflect")?.is_some()
                        {
                            return Ok(Disposition::Discarded);
                        }
                        (position, expr)
                    };
                    self.expression(context, scope, site, target, 0)?;
                    self.connection.cached_execute("DELETE FROM resolution_candidates WHERE NOT EXISTS
                        (SELECT 1 FROM symbols s WHERE s.id=resolution_candidates.id AND s.kind IN ('method','function')
                          AND NOT EXISTS (SELECT 1 FROM bindings b WHERE b.file_id=s.file_id AND b.target_local=s.local_id AND b.kind IN ('python_property','callable_accessor')))",[])?;
                    self.rule = "static_member_invocation";
                    self.reason = Some("a statically named member is invoked at this call site");
                    return Ok(Disposition::Handled);
                }
                _ => {}
            }
        }
        if self.relation == "depends_on"
            && let Some((kind, key)) = crate::domain::semantic::Key::split(expression)
        {
            return self.semantic(context, expression, kind, key);
        }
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
            "@address" if matches!(context.language, Language::C | Language::Cpp) => {
                self.expression(context, scope, position, payload, 0)?;
                if let Some(work) = &mut self.ram {
                    let catalog = work.catalog;
                    work.restrict(|id| catalog.is_function(id))?;
                } else {
                    self.connection.cached_execute(
                        "DELETE FROM resolution_candidates WHERE NOT EXISTS (
                    SELECT 1 FROM symbols WHERE id=resolution_candidates.id AND kind='function')",
                        [],
                    )?;
                }
                if !self.has_candidates()? {
                    return Ok(Disposition::Discarded);
                }
                self.rule = "explicit_function_value_reference";
            }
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
            "@callback" if self.relation == "event_handler" => {
                return self.component_callback(context, scope, position, payload);
            }
            "@validator" => {
                self.source_override=self.connection.cached_row(
                    "SELECT CASE WHEN count(*)=1 THEN min(target) END FROM http_routes WHERE file=?1 AND slot=?2 AND last=1",
                    rusqlite::params![context.id,position],|r|r.get(0))?;
                if self.source_override.is_none() {
                    return Ok(Disposition::Discarded);
                }
                self.expression(context, scope, position, payload, 0)?;
                self.rule = "route_validation_schema";
            }
            "@signal" => {
                self.connection.cached_execute(
                    "INSERT OR IGNORE INTO resolution_candidates SELECT id FROM symbols_rows
                     WHERE file_id=?1 AND name_key=(SELECT id FROM atoms WHERE value=?2)
                     AND owner_id=(SELECT id FROM symbols_rows WHERE file_id=?1 AND local_id=0)
                     AND signature IN (SELECT id FROM atoms WHERE value IN ('state','derived','context'))",
                     rusqlite::params![context.id,payload])?;
                if !self.has_candidates()? {
                    return Ok(Disposition::Discarded);
                }
                self.rule = "template_state_read";
            }
            "@action" => {
                self.expression(context, scope, position, payload, 0)?;
                let server: bool = self.connection.cached_row(
                    "SELECT EXISTS(
                    SELECT 1 FROM resolution_candidates r CROSS JOIN symbols_rows s ON s.id=r.id
                    CROSS JOIN bindings_rows b ON b.file_id=s.file_id AND b.target_local=s.local_id
                    WHERE b.kind=(SELECT id FROM atoms WHERE value='server_action'))",
                    [],
                    |r| r.get(0),
                )?;
                if server {
                    self.rule = "server_action";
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
                    self.rule = if self.relation == "contains" {
                        "syntax_containment"
                    } else {
                        "local_data_dependency"
                    };
                }
            }
            _ if self.template_input(context, scope, position, kind, payload)? => {}
            _ if self.file_input(context, kind, payload)? => {}
            _ => return Ok(Disposition::Unhandled),
        }
        Ok(Disposition::Handled)
    }
}
