// Purpose: Resolve injection tokens at their declaring module and project an invoked member.
// Pattern: Indexed provider join with cycle detection.
// Usage: Contract requests and member invocations enter the same lookup and dependency journal.
// Related: crates/kodstar-core/src/infrastructure/parse/injection.rs, crates/kodstar-core/src/application/analysis/resolve/inputs.rs.

use super::{FileContext, Lookup};
use crate::{
    Result,
    domain::semantic::{Provider, Space},
};
use std::collections::BTreeSet;

impl Lookup<'_, '_> {
    pub(super) fn provider(
        &mut self,
        origin: &FileContext,
        key: &str,
        member: Option<&str>,
    ) -> Result<()> {
        let mut current = key.to_owned();
        let mut visited = BTreeSet::new();
        loop {
            if visited.len() >= 1024 || !visited.insert(current.clone()) {
                self.reason = Some("cyclic or excessive provider alias chain");
                return Ok(());
            }
            let (base, end) = Provider::range(&current);
            let direct = Space::Service.key(&current).stored();
            let mut stmt = self.connection.cached_prepare(
                "SELECT t.name,s.id,s.file_id,s.scope_id,s.start_byte,s.kind
                 FROM contract_targets t CROSS JOIN symbols s
                 ON s.file_id=t.file_id AND s.local_id=t.local_id
                 WHERE t.name>=?1 AND t.name<?2 AND s.language=?3 LIMIT 2",
            )?;
            let mut providers = Vec::new();
            for (lo, hi) in [(&base, &end), (&direct, &format!("{direct}#"))] {
                let mut rows = stmt.query(rusqlite::params![lo, hi, origin.language.as_str()])?;
                while let Some(row) = rows.next()? {
                    let name: String = row.get(0)?;
                    if lo == &direct && name != direct {
                        continue;
                    }
                    providers.push((
                        name,
                        row.get::<_, i64>(1)?,
                        row.get::<_, i64>(2)?,
                        row.get::<_, u32>(3)?,
                        row.get::<_, usize>(4)?,
                        row.get::<_, String>(5)?,
                    ));
                }
                if !providers.is_empty() {
                    break;
                }
            }
            self.dependency("contract", &direct, !providers.is_empty())?;
            if providers.len() != 1 {
                if providers.is_empty()
                    && visited.len() == 1
                    && member.is_some()
                    && matches!(
                        origin.language,
                        crate::Language::Java | crate::Language::CSharp
                    )
                {
                    return Ok(());
                }
                self.reason = Some(if providers.is_empty() {
                    "no static injection provider"
                } else {
                    "multiple injection providers match this token"
                });
                self.candidate_only = true;
                for (name, id, ..) in providers {
                    if name == direct {
                        self.connection.cached_execute(
                            "INSERT OR IGNORE INTO resolution_candidates VALUES(?)",
                            [id],
                        )?;
                    }
                }
                return Ok(());
            }
            let (name, id, file, scope, at, kind) = providers.remove(0);
            if let Some(raw) = name.strip_prefix(&base) {
                let op = Provider::read(raw);
                if let Provider::Alias(value) = op {
                    current = value.to_owned();
                    continue;
                }
                let Some(context) = super::context(self.connection, file, Some(origin.language))?
                else {
                    return Ok(());
                };
                match op {
                    Provider::Class(value) => self.expression(&context, scope, at, value, 0)?,
                    Provider::Factory(value) if member.is_some() => {
                        self.call_result(&context, scope, at, value, 0)?
                    }
                    Provider::Factory(value) => self.expression(&context, scope, at, value, 0)?,
                    _ => {
                        self.reason = Some("provider is determined by runtime configuration");
                        return Ok(());
                    }
                }
            } else {
                self.connection.cached_execute(
                    "INSERT OR IGNORE INTO resolution_candidates VALUES(?)",
                    [id],
                )?;
                if member.is_some() && matches!(kind.as_str(), "method" | "function") {
                    self.return_types(0, super::returns::ValueSource::Call)?;
                }
            }
            if let Some(member) = member {
                self.members(member)?;
                self.rule = "injected_member";
                self.reason = Some("unique static provider and a matching member");
            } else {
                self.rule = "contract_identity";
                self.reason = Some("explicit dependency injection binding");
            }
            return Ok(());
        }
    }
}
