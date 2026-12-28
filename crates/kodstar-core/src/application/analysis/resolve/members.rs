// Purpose: 명시적 소유·상속 경로의 멤버 조회와 override 우선순위.
// Pattern: Simple Module.
// Usage: lexical·module lookup이 식별한 receiver 후보에 적용.
// Related: crates/kodstar-core/src/application/analysis/resolve/lexical.rs, crates/kodstar-core/src/application/analysis/resolve/members/inheritance.rs.

use crate::application::analysis::resolve::Lookup;
use crate::domain::{diagnostics::Result, languages::Language};
use crate::infrastructure::index::cached::Sql;

mod inheritance;

#[cfg(test)]
mod tests;

// Only the full pass has an immutable set of base edges at this point.
// Each reader owns its temporary table. Incremental and base-phase calls
// continue consulting the live relation view.
pub(super) fn prepare(c: &Sql<'_>) -> Result<bool> {
    c.execute_batch(
        "CREATE TEMP TABLE IF NOT EXISTS resolution_member_bases(
            source_id INTEGER,target_id INTEGER,fact_id INTEGER,PRIMARY KEY(source_id,target_id,fact_id)) WITHOUT ROWID;
         DELETE FROM resolution_member_bases;
         INSERT OR IGNORE INTO resolution_member_bases
         SELECT r.source_id,r.target_id,r.fact_id FROM relationship_rows r
         CROSS JOIN facts_rows f ON f.id=r.fact_id
         WHERE r.resolution='resolved' AND r.target_id IS NOT NULL
           AND f.relation IN (SELECT id FROM atoms WHERE value IN ('inherits','implements','mixes_in'));",
    )?;
    Ok(true)
}

// Only use for statements whose graph predicates require a resolved
// inheritance, implementation or mixin edge. Preserve the live column names.
pub(super) fn indexed_bases(sql: &str) -> String {
    sql.replace("relationship_rows", "(SELECT source_id,target_id,fact_id,'resolved' AS resolution FROM resolution_member_bases)")
}

impl Lookup<'_, '_> {
    pub(super) fn use_members(&self) -> Result<()> {
        self.connection
            .cached_execute("DELETE FROM resolution_candidates", [])?;
        self.connection.cached_execute(
            "INSERT INTO resolution_candidates SELECT id FROM resolution_members",
            [],
        )?;
        Ok(())
    }

    pub(super) fn members(&mut self, member: &str) -> Result<()> {
        if self.member_depth >= 32 {
            self.reason = Some("member type lookup depth limit");
            self.reset_targets()?;
            return Ok(());
        }
        self.member_depth += 1;
        let result = self.member_targets(member);
        self.member_depth -= 1;
        result
    }

    fn member_targets(&mut self, member: &str) -> Result<()> {
        let member = if self.language == Language::Rust {
            member.trim_end_matches('!')
        } else {
            member
        };
        let elixir = self.language == Language::Elixir;
        let keyed = matches!(self.language, Language::Rust | Language::Kotlin);
        let key = keyed.then(|| self.language.lookup_key(member));
        let member = key.as_deref().unwrap_or(member);
        let (member, arity) = if elixir {
            member
                .rsplit_once('/')
                .and_then(|(n, a)| a.parse::<u32>().ok().map(|a| (n, Some(a))))
                .unwrap_or((member, None))
        } else {
            (member, None)
        };
        // No field or inherited member can be reached from an empty receiver.
        // External receivers still need their member path and the same rule.
        if matches!(
            self.language,
            Language::JavaScript
                | Language::TypeScript
                | Language::Java
                | Language::Kotlin
                | Language::Scala
                | Language::Swift
                | Language::Php
        ) && !self.has_candidates()?
        {
            self.external_members(member)?;
            self.rule = if self.language == Language::Php {
                "php_class_trait_parent_member"
            } else {
                "explicit_owner_or_receiver_type"
            };
            return Ok(());
        }
        self.field_types()?;
        self.property_types()?;
        self.external_members(member)?;
        if self.rust_macro_members(member)? {
            return Ok(());
        }
        if self.language == Language::Ruby {
            return self.ruby_members(member);
        }
        if self.language == Language::Php {
            return self.php_members(member);
        }
        if self.python_members(member, false)? {
            return Ok(());
        }
        if self.language == Language::Cpp && self.cpp_namespace_member(member)? {
            return Ok(());
        }
        self.rule = "explicit_owner_or_receiver_type";
        if self.indexed_members(member)? {
            return self.rust_targets();
        }
        if !self
            .prepared
            .catalog
            .as_ref()
            .map(|graph| graph.resolve_members(self.connection, member, keyed))
            .transpose()?
            .unwrap_or(false)
        {
            self.query_members(member, keyed)?;
        }
        if self.language == Language::Cpp {
            self.cpp_member_condition()?;
        }
        if let Some(arity) = arity {
            self.connection.cached_execute("DELETE FROM resolution_candidates WHERE id IN (SELECT id FROM symbols WHERE language='elixir' AND exported=0)",[])?;
            self.connection.cached_execute(
                "DELETE
                FROM resolution_candidates
                WHERE NOT EXISTS(SELECT 1
                FROM symbols s
                JOIN bindings b ON b.file_id=s.file_id
                AND b.target_local=s.local_id
                WHERE s.id=resolution_candidates.id
                AND b.kind='elixir_function'
                AND CAST(b.imported_name AS INTEGER)<=?1
                AND CAST(b.module_name AS INTEGER)>=?1)",
                [arity],
            )?;
        }
        self.rust_targets()?;
        if self.language == Language::Swift {
            self.connection.cached_execute("DELETE FROM resolution_candidates WHERE EXISTS (
                SELECT 1 FROM symbols_rows s JOIN files_rows target ON target.id=s.file_id
                JOIN facts_rows fact ON fact.id=?1 JOIN files_rows caller ON caller.id=fact.file_id
                WHERE s.id=resolution_candidates.id AND s.exported=0 AND (target.package<>caller.package OR target.module<>caller.module))",[self.fact])?;
        }
        if self.language == Language::Go {
            self.connection.cached_execute("DELETE FROM resolution_candidates WHERE EXISTS (
                SELECT 1 FROM symbols_rows s JOIN files_rows target ON target.id=s.file_id
                JOIN facts_rows fact ON fact.id=?1 JOIN files_rows caller ON caller.id=fact.file_id
                WHERE s.id=resolution_candidates.id AND s.exported=0 AND (target.package<>caller.package OR target.module<>caller.module OR target.declared_module<>caller.declared_module))",[self.fact])?;
        }
        if matches!(self.language, Language::Zig) {
            self.connection.cached_execute("DELETE FROM resolution_candidates WHERE EXISTS (SELECT 1 FROM symbols s WHERE s.id=resolution_candidates.id AND s.exported=0 AND s.file_id<>(SELECT file_id FROM facts WHERE id=?1))",[self.fact])?;
        }
        Ok(())
    }

    fn query_members(&self, member: &str, keyed: bool) -> Result<()> {
        self.connection
            .cached_execute("DELETE FROM resolution_members", [])?;

        self.connection.cached_execute(
            inheritance::query(self.prepared.member_bases),
            rusqlite::params![member, keyed],
        )?;
        self.connection.cached_execute(
            "INSERT OR IGNORE INTO resolution_members
            SELECT m.id FROM resolution_candidates c CROSS JOIN symbols_rows t ON t.id=c.id
            CROSS JOIN atoms q ON q.id=t.qualified_id
            CROSS JOIN symbols_rows m ON m.qualified_id=(SELECT id FROM atoms WHERE value=q.value||'::'||?1)
            CROSS JOIN files_rows mf ON mf.id=m.file_id CROSS JOIN files_rows tf ON tf.id=t.file_id
            WHERE mf.language=tf.language AND mf.module=tf.module AND mf.package=tf.package
              AND t.kind_value IS NOT (SELECT id FROM atoms WHERE value='file')
              AND t.language IS NOT (SELECT id FROM atoms WHERE value='scala')",
            [member],
        )?;
        self.use_members()
    }
}
