// Purpose: 정의의 원본 위치·논리 식별자와 소유자 저장.
// Pattern: Storage Writer.
// Usage: FactWriter가 한 definition 사실을 위임.
// Related: crates/kodstar-core/src/infrastructure/index/facts.rs, crates/kodstar-core/src/infrastructure/index/fact_statements.rs.

use super::{FactWriter, FileFacts};
use crate::domain::{
    diagnostics::{Error, Result},
    facts::Definition,
    languages::Language,
};
use rusqlite::params;

impl FileFacts {
    // Only replacement files start empty. A set bit might be a collision or
    // an overload, so the database still decides the exact ordinal then.
    fn first_name(&mut self, qualified: i64) -> bool {
        if !self.can_batch() {
            return false;
        }
        let slot = qualified as u8;
        let word = &mut self.seen_names[usize::from(slot / 64)];
        let bit = 1u64 << (slot % 64);
        let first = *word & bit == 0;
        *word |= bit;
        first
    }

    // Different files can interleave on the same writer.
    fn remember(&mut self, local: u32, id: i64) {
        if local == 0 {
            self.root_symbol = Some(id);
        } else {
            self.sources[local as usize % self.sources.len()] = Some((local, id));
        }
    }
}

impl FactWriter<'_> {
    pub(super) fn local_symbol(&self, context: &mut FileFacts, local: u32) -> Result<i64> {
        if local == 0
            && let Some(root) = context.root_symbol
        {
            return Ok(root);
        }
        if let Some((previous, id)) = context.sources[local as usize % context.sources.len()]
            && previous == local
        {
            return Ok(id);
        }
        let id = self
            .statements
            .local_symbol
            .integer(params![context.id, local])
            .map_err(|error| {
                let kind = error.kind;
                let mut wrapped = Error::caused_by("read file-local symbol for syntax fact", error);
                wrapped.kind = kind;
                wrapped
            })?;
        context.remember(local, id);
        Ok(id)
    }

    pub(super) fn definition(
        &mut self,
        context: &mut FileFacts,
        language: Language,
        definition: Definition,
    ) -> Result<()> {
        let file = context.id;
        if context.preserve {
            let span = definition.span;
            return self.statements.update_definition.execute(params![
                span.start_byte,
                span.end_byte,
                span.line,
                span.column,
                span.end_line,
                span.end_column,
                file,
                definition.local_id
            ]);
        }
        let owner = definition
            .owner
            .map(|owner| self.local_symbol(context, owner))
            .transpose()?;
        let (name, name_key) = self.name_ids(language, &definition.name)?;
        let qualified = if definition.qualified_name == definition.name {
            name
        } else {
            self.atoms.intern(&definition.qualified_name)?
        };
        let kind = self.atoms.intern(definition.kind.as_str())?;
        let signature = self.atoms.intern(&definition.signature)?;
        let condition = self.atoms.optional(definition.condition.as_deref())?;
        let language_id = self.atoms.language(language)?;
        let ordinal = if context.first_name(qualified) {
            0
        } else {
            self.statements
                .ordinal
                .integer(params![file, qualified, kind, signature, condition])?
        };
        let mut hasher = blake3::Hasher::new();
        for part in [
            language.as_str().as_bytes(),
            context.package.as_bytes(),
            context.module.as_bytes(),
            context.path.as_slice(),
            definition.qualified_name.as_bytes(),
            definition.kind.as_str().as_bytes(),
            definition.signature.as_bytes(),
            definition.condition.as_deref().unwrap_or("").as_bytes(),
            &ordinal.to_le_bytes(),
        ] {
            hasher.update(&(part.len() as u64).to_le_bytes());
            hasher.update(part);
        }
        let identity = hasher.finalize();
        let span = definition.span;
        self.statements.definition.execute(params![
            file,
            definition.local_id,
            definition.scope,
            identity.as_bytes().as_slice(),
            name,
            name_key,
            qualified,
            kind,
            signature,
            condition,
            owner,
            definition.exported,
            span.start_byte,
            span.end_byte,
            span.line,
            span.column,
            span.end_line,
            span.end_column,
            language_id
        ])?;

        let id = self.connection.last_insert_rowid();
        context.remember(definition.local_id, id);
        if context.addition.is_some() {
            self.connection
                .execute("INSERT OR IGNORE INTO append_symbols VALUES(?1)", [id])?;
        }
        Ok(())
    }
}
