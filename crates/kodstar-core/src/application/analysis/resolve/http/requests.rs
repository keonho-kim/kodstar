// Purpose: HTTP 요청·등록·응답·DOM ID 사실을 근거가 확인된 대상으로 연결.
// Pattern: Resolution Adapter.
// Usage: Lookup의 입력 dispatcher가 웹 사실을 전달.
// Related: crates/kodstar-core/src/application/analysis/resolve/http/routes.rs, crates/kodstar-core/src/domain/web/mod.rs.

use super::super::{FileContext, Lookup, inputs::Disposition};
use crate::domain::{
    diagnostics::{Error, Result},
    web::{self, Route},
};
use rusqlite::{OptionalExtension, params};

impl Lookup<'_, '_> {
    pub(in crate::application::analysis::resolve) fn http_input(
        &mut self,
        context: &FileContext,
        expression: &str,
    ) -> Result<Option<Disposition>> {
        if self.relation == "http_request"
            || self.relation == "renders"
            || expression.starts_with("@dom-target:")
        {
            let response = self.hono_response_origin(context)?;
            if response == Some(false) || (self.relation == "renders" && response.is_none()) {
                return Ok(Some(Disposition::Discarded));
            }
        }
        if self.relation == "http_request" {
            self.rule = "static_http_route_candidate";
            self.candidate_only = true;
            self.reason = Some(
                "URL matches a project route; deployed origin and runtime middleware are not established",
            );
            let Some((method, url)) = expression.split_once(' ') else {
                return Ok(Some(Disposition::Handled));
            };
            let Some(path) = web::request_path(url) else {
                self.reason = Some(
                    "HTTP URL is dynamic, external or requires an established document base URL",
                );
                return Ok(Some(Disposition::Handled));
            };
            self.http_link(method, &path, false, true)?;
            return Ok(Some(Disposition::Handled));
        }
        if self.relation == "handles" {
            let data:Option<(u32,usize,String)>=self.connection.cached_row("SELECT b.scope_id,b.start_byte,b.module_name FROM bindings b JOIN facts f ON f.file_id=b.file_id AND f.start_byte=b.start_byte WHERE f.id=?1 AND b.kind='http_route' LIMIT 1",[self.fact],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?))).optional()?;
            let Some((scope, position, data)) = data else {
                return Ok(Some(Disposition::Discarded));
            };
            let route: Route = serde_json::from_str(&data)
                .map_err(|e| Error::caused_by("invalid route evidence", e))?;
            self.rule = if let Some(app) = &route.app {
                if self.hono_app(context, scope, position, app, 0)?.is_none() {
                    return Ok(Some(Disposition::Discarded));
                }
                if route.method == "USE" || !route.last {
                    "explicit_hono_middleware_registration"
                } else {
                    "explicit_hono_registration"
                }
            } else {
                "explicit_route_registration"
            };
            self.reason = Some("route handler is not statically established");
            self.connection.cached_execute("INSERT OR IGNORE INTO resolution_candidates SELECT target FROM http_routes WHERE file=?1 AND slot=?2",params![context.id,position])?;
            return Ok(Some(Disposition::Handled));
        }
        if self.relation == "renders" {
            let (scope, position): (u32, usize) = self.connection.cached_row(
                "SELECT scope_id,start_byte FROM facts WHERE id=?1",
                [self.fact],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?;
            self.expression(context, scope, position, expression, 0)?;
            self.rule = "explicit_hono_component_response";
            return Ok(Some(Disposition::Handled));
        }
        if let Some(selector) = expression.strip_prefix("@dom-target:") {
            self.rule = "explicit_htmx_dom_target";
            self.reason = Some("DOM target requires a unique static #id in the same document");
            let Some(id) = selector.strip_prefix('#').filter(|s| {
                !s.is_empty()
                    && s.chars()
                        .all(|c| c.is_alphanumeric() || matches!(c, '_' | '-'))
            }) else {
                return Ok(Some(Disposition::Handled));
            };
            let count: usize = self.connection.cached_row(
                "SELECT COUNT(*) FROM bindings WHERE file_id=?1 AND kind='dom_id' AND name=?2",
                params![context.id, format!("@dom-id:{id}")],
                |r| r.get(0),
            )?;
            if count == 1 {
                self.connection.cached_execute("INSERT OR IGNORE INTO resolution_candidates SELECT id FROM symbols WHERE file_id=?1 AND kind='file'",[context.id])?;
            }
            return Ok(Some(Disposition::Handled));
        }
        Ok(None)
    }
}

impl Lookup<'_, '_> {
    fn hono_response_origin(&mut self, context: &FileContext) -> Result<Option<bool>> {
        let value:Option<(u32,usize,String)>=self.connection.cached_row("SELECT b.scope_id,b.start_byte,b.module_name FROM bindings b JOIN facts f ON f.file_id=b.file_id AND f.start_byte=b.start_byte WHERE f.id=?1 AND b.kind='hono_response' LIMIT 1",[self.fact],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?))).optional()?;
        let Some((scope, position, receiver)) = value else {
            return Ok(None);
        };
        let registered: bool = self.connection.cached_row(
            "SELECT EXISTS(SELECT 1 FROM http_routes WHERE target=?1)",
            [self.source],
            |r| r.get(0),
        )?;
        if !registered {
            return Ok(Some(false));
        }
        let parameter:Option<u32>=self.connection.cached_row("SELECT b.target_local FROM bindings b JOIN symbols s ON s.file_id=b.file_id AND s.local_id=b.target_local WHERE s.id=?1 AND b.kind='hono_context' AND b.module_name=?2 LIMIT 1",params![self.source,receiver],|r|r.get(0)).optional()?;
        Ok(Some(
            self.binding(context, scope, position, &receiver)?
                .is_some_and(|b| b.kind == "parameter" && Some(b.scope) == parameter),
        ))
    }
}

impl Lookup<'_, '_> {
    /// Literal method/path pairs take precedence within one protocol layer.
    /// An API contract is a separate hop from its implementation.
    pub(in crate::application::analysis::resolve) fn http_link(
        &mut self,
        method: &str,
        path: &str,
        api: bool,
        markup: bool,
    ) -> Result<bool> {
        let exact = self.insert_routes(method, path, api, false)?;
        if !api && (markup || !self.has_candidates()?) {
            self.insert_routes("ALL", path, false, false)?;
            if markup {
                self.insert_routes("USE", path, false, false)?;
                self.insert_routes(method, path, false, true)?;
            }
        }
        let found = self.has_candidates()?;
        self.dependency(
            if api { "api_route" } else { "http_route" },
            &format!("{method} {path}"),
            found,
        )?;
        if found && (!markup || exact == 1 && !path.contains([':', '*'])) {
            self.rule = "literal_http_route";
            self.candidate_only = false;
            self.reason = Some("the static method and route match; deployment is not established");
        }
        Ok(found)
    }

    /// Probe a prefix only at segment boundaries. Each parameterized
    /// declaration belongs to exactly one bucket, even after a mount.
    fn insert_routes(
        &self,
        method: &str,
        path: &str,
        api: bool,
        middleware: bool,
    ) -> Result<usize> {
        let any_stage = matches!(method, "USE" | "ALL");
        let exact=self.connection.cached_execute(
            "INSERT OR IGNORE INTO resolution_candidates
             SELECT target FROM http_effective WHERE method=?1 AND path=?2 AND (root='api')=?3 AND (?4 OR last=?5)",
             params![method,path,api,any_stage,!middleware])?;
        if (exact > 0 && !any_stage) || path.contains([':', '*']) {
            return Ok(exact);
        }
        let mut candidates=self.connection.cached_prepare(
            "SELECT path,target FROM http_effective WHERE method=?1 AND prefix=?2 AND prefix IS NOT NULL
             AND (root='api')=?3 AND (?4 OR last=?5)")?;
        for offset in path
            .match_indices('/')
            .map(|(i, _)| i)
            .chain(std::iter::once(path.len()))
        {
            let mut rows = candidates.query(params![
                method,
                &path[..offset],
                api,
                any_stage,
                !middleware
            ])?;
            while let Some(row) = rows.next()? {
                if web::route_matches(&row.get::<_, String>(0)?, path) {
                    self.connection.cached_execute(
                        "INSERT OR IGNORE INTO resolution_candidates VALUES(?)",
                        [row.get::<_, i64>(1)?],
                    )?;
                }
            }
        }
        Ok(exact)
    }
}
