// Purpose: Link language-independent contract consumers to the published graph.
// Pattern: Indexed join over provider identities.
// Usage: Input resolution dispatches normalized keys from every language and embedded format.
// Related: crates/kodstar-core/src/domain/semantic.rs, crates/kodstar-core/src/application/analysis/resolve/http/requests.rs.

use super::{FileContext, Lookup, inputs::Disposition};
use crate::{
    Result,
    domain::{semantic::Space, web},
};

impl Lookup<'_, '_> {
    pub(super) fn semantic(
        &mut self,
        context: &FileContext,
        expression: &str,
        kind: Space,
        key: &str,
    ) -> Result<Disposition> {
        if kind == Space::Service {
            self.provider(context, key, None)?;
            return Ok(Disposition::Handled);
        }
        if matches!(
            kind,
            Space::Api | Space::ApiPattern | Space::Handler | Space::Navigation
        ) {
            if let Some((method, path)) = key.split_once(' ') {
                let normal = if matches!(kind, Space::ApiPattern | Space::Handler) {
                    web::pattern(path)
                } else {
                    web::request_path(path)
                };
                if let Some(path) = normal {
                    if matches!(kind, Space::Api | Space::ApiPattern)
                        && self.http_link(method, &path, true, false)?
                    {
                        return Ok(Disposition::Handled);
                    }
                    if !self.http_link(method, &path, false, false)? && kind == Space::Navigation {
                        return Ok(Disposition::Discarded);
                    }
                }
            }
            return Ok(Disposition::Handled);
        }
        if kind == Space::Channel {
            return self.channel(expression);
        }
        let mut targets = self.connection.cached_prepare(
            "SELECT s.id FROM contract_targets t CROSS JOIN symbols_rows s
             ON s.file_id=t.file_id AND s.local_id=t.local_id WHERE t.name=?1 ORDER BY s.id",
        )?;
        let mut rows = targets.query([expression])?;
        let mut found = false;
        while let Some(row) = rows.next()? {
            let id: i64 = row.get(0)?;
            self.connection.cached_execute(
                "INSERT OR IGNORE INTO resolution_candidates VALUES(?1)",
                [id],
            )?;
            found = true;
        }
        self.dependency("contract", expression, found)?;
        if !found
            && matches!(
                kind,
                Space::Layout | Space::Load | Space::Token | Space::Context
            )
        {
            return Ok(Disposition::Discarded);
        }
        self.rule = "contract_identity";
        self.reason = Some(if found {
            "matching contract identity; runtime binding is not established"
        } else {
            "no provider of this contract in the index"
        });
        Ok(Disposition::Handled)
    }

    // Context is request-local. A key supplied in an unrelated Hono app or
    // outside the handler's middleware path must never satisfy a read.
    fn channel(&mut self, key: &str) -> Result<Disposition> {
        let mut q = self.connection.cached_prepare(
            "SELECT p.id,w.path,r.path FROM contract_targets t
             CROSS JOIN symbols_rows p ON p.file_id=t.file_id AND p.local_id=t.local_id
             CROSS JOIN http_routes w ON w.target=p.id
             CROSS JOIN http_routes r ON r.target=?2 AND r.root=w.root
             WHERE t.name=?1 AND w.slot<r.slot AND (w.method='USE' OR w.last=0)
               AND (w.method IN ('USE','ALL') OR r.method=w.method)",
        )?;
        let mut rows = q.query(rusqlite::params![key, self.source])?;
        let mut found = false;
        while let Some(row) = rows.next()? {
            if web::route_matches(&row.get::<_, String>(1)?, &row.get::<_, String>(2)?) {
                self.connection.cached_execute(
                    "INSERT OR IGNORE INTO resolution_candidates VALUES(?)",
                    [row.get::<_, i64>(0)?],
                )?;
                found = true;
            }
        }
        self.dependency("contract", key, found)?;
        if !found {
            return Ok(Disposition::Discarded);
        }
        self.rule = "contract_identity";
        self.reason = Some("a registered middleware provides this key on the same app and path");
        Ok(Disposition::Handled)
    }
}

impl Lookup<'_, '_> {
    pub(super) fn component_callback(
        &mut self,
        ctx: &FileContext,
        scope: u32,
        at: usize,
        raw: &str,
    ) -> Result<Disposition> {
        let Some((component, pair)) = raw.split_once('#') else {
            return Ok(Disposition::Discarded);
        };
        let Some((prop, handler)) = pair.split_once('#') else {
            return Ok(Disposition::Discarded);
        };
        self.expression(ctx, scope, at, component, 0)?;
        if self.has_externals() || self.candidate_only {
            return Ok(Disposition::Discarded);
        }
        let Some(child) = self.prepared.single_candidate()? else {
            return Ok(Disposition::Discarded);
        };
        let key = Space::Prop.key(prop).stored();
        let consumes:bool=self.connection.cached_row(
            "SELECT EXISTS(SELECT 1 FROM symbols_rows s CROSS JOIN contract_targets t ON t.file_id=s.file_id AND t.local_id=s.local_id
                WHERE s.id=?1 AND t.name=?2)",rusqlite::params![child,key],|r|r.get(0))?;
        self.dependency("contract", &key, consumes)?;
        if !consumes {
            return Ok(Disposition::Discarded);
        }
        self.reset_targets()?;
        if handler.is_empty() {
            if let Some(id) = self.source {
                self.connection
                    .cached_execute("INSERT INTO resolution_candidates VALUES(?)", [id])?;
            }
        } else {
            self.expression(ctx, scope, at, handler, 0)?;
        }
        if !self.has_candidates()? {
            return Ok(Disposition::Discarded);
        }
        self.source_override = Some(child);
        self.rule = "component_callback";
        self.reason = Some(
            "the component consumes this supplied callback; invocation depends on the rendered instance",
        );
        Ok(Disposition::Handled)
    }
}
