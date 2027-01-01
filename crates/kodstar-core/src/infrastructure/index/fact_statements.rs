// Purpose: fact 저장에 필요한 고정 SQL과 개별·일괄 INSERT의 행 구성.
// Pattern: Prepared Statements.
// Usage: FactWriter가 transaction 동안 하나를 소유하고 파일들에서 재사용.
// Related: crates/kodstar-core/src/infrastructure/index/facts.rs, crates/kodstar-core/src/infrastructure/index/fixed.rs.

use super::fixed::{Budget, Plan};
use crate::domain::diagnostics::{Error, Result};
use crate::domain::facts::Scope;
use rusqlite::{Connection, ToSql, params};
use std::rc::Rc;

const BATCH_ROWS: usize = 16;
const SCOPE: &str = "INSERT INTO scopes(file_id,local_id,parent,start_byte,end_byte)";
const BIND: &str = "INSERT INTO bindings_rows(file_id,scope_id,name,name_key,target_local,module_name,imported_name,type_name,kind,start_byte,end_byte,namespace)";
const PROGRAM: &str = "INSERT INTO program_ir(file_id,local_id,body)";
const USAGE: &str = "INSERT INTO facts_rows(file_id,source_id,scope_id,expression,relation,condition,type_only,start_byte,end_byte,line,column_byte,end_line,end_column_byte,language)";

pub(super) struct Statements<'conn> {
    budget: Rc<Budget<'conn>>,
    pub(super) scope: Insert<'conn>,
    pub(super) definition: Plan<'conn>,
    pub(super) binding: Insert<'conn>,
    program: Insert<'conn>,
    pub(super) usage: Insert<'conn>,
    pub(super) ordinal: Plan<'conn>,
    pub(super) local_symbol: Plan<'conn>,
    pub(super) declared_module: Plan<'conn>,
    pub(super) module: Plan<'conn>,
    pub(super) update_scope: Plan<'conn>,
    pub(super) update_definition: Plan<'conn>,
    pub(super) update_callable_span: Plan<'conn>,
    pub(super) move_binding: Plan<'conn>,
    pub(super) move_usage: Plan<'conn>,
}

impl<'conn> Statements<'conn> {
    pub(super) fn new(connection: &'conn Connection) -> Result<Self> {
        let budget = Budget::new(
            connection,
            "prepared fact statements exceed the working-memory read budget",
        )?;
        Ok(Self {
            scope: Insert::new(&budget, SCOPE, 5)?,
            definition: budget.prepare("INSERT INTO symbols_rows(file_id,local_id,scope_id,syntax_key,name,name_key,syntax_qualified_name,syntax_kind,signature,condition,owner_id,exported,start_byte,end_byte,line,column_byte,end_line,end_column_byte,language)
            VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17,?18,?19)")?,
            binding: Insert::new(&budget, BIND, 12)?,
            program: Insert::new(&budget,PROGRAM,3)?,
            usage: Insert::new(&budget, USAGE, 14)?,
            ordinal: budget.prepare("SELECT COUNT(*) FROM symbols_rows
            WHERE file_id=?1 AND qualified_id=?2 AND kind_value=?3 AND signature=?4 AND condition IS ?5")?,
            local_symbol: budget.prepare("SELECT id FROM symbols_rows
            WHERE file_id=?1 AND local_id=?2")?,
            declared_module: budget.prepare("UPDATE files_rows SET declared_module=?1
            WHERE id=?2")?,
            module: budget.prepare("UPDATE files_rows SET module=?1,declared_module=?1
            WHERE id=?2")?,
            update_scope: budget.prepare("UPDATE scopes SET start_byte=?1,end_byte=?2 WHERE file_id=?3 AND local_id=?4")?,
            update_definition: budget.prepare("UPDATE symbols_rows SET start_byte=?1,end_byte=?2,line=?3,column_byte=?4,end_line=?5,end_column_byte=?6 WHERE file_id=?7 AND local_id=?8")?,
            update_callable_span: budget.prepare("UPDATE bindings_rows SET start_byte=?1,end_byte=?2 WHERE file_id=?3 AND target_local=?4
             AND kind=(SELECT id FROM atoms WHERE value=?5)")?,
            move_binding: budget.prepare("UPDATE bindings_rows SET start_byte=?1,end_byte=?2 WHERE file_id=?3 AND id<=?4 AND start_byte=?5 AND end_byte=?6")?,
            move_usage: budget.prepare("UPDATE facts_rows SET start_byte=?1,end_byte=?2,line=?3,column_byte=?4,end_line=?5,end_column_byte=?6 WHERE file_id=?7 AND id<=?8 AND start_byte=?9 AND end_byte=?10")?,
            budget,
        })
    }

    pub(super) fn remaining(&self) -> usize {
        self.budget.remaining()
    }

    pub(super) fn start_batches(&mut self, rows: usize) -> Result<bool> {
        if rows < BATCH_ROWS {
            return Ok(false);
        }
        if self.scope.batch.is_some() {
            return Ok(true);
        }
        if self.remaining() < 1 << 20 {
            return Ok(false);
        }
        let scope = self.scope.prepare_batch(&self.budget)?;
        let binding = self.binding.prepare_batch(&self.budget)?;
        let program = self.program.prepare_batch(&self.budget)?;
        let usage = self.usage.prepare_batch(&self.budget)?;
        if self.remaining() >= self.budget.limit.div_ceil(2) {
            self.scope.batch = Some(scope);
            self.binding.batch = Some(binding);
            self.program.batch = Some(program);
            self.usage.batch = Some(usage);
            return Ok(true);
        }
        Ok(false)
    }

    pub(super) fn insert_program(
        &mut self,
        file: i64,
        owner: u32,
        body: &[u8],
        grouped: bool,
    ) -> Result<()> {
        // Scope and binding batches contain integers. A program also holds
        // a blob, so reserve at most one equal share of the free budget.
        let batch = grouped && body.len() <= self.remaining() / BATCH_ROWS;
        if !batch {
            self.program.flush()?;
        }
        self.program.push(params![file, owner, body], batch)
    }

    pub(super) fn insert_scope(&mut self, file: i64, scope: &Scope, grouped: bool) -> Result<()> {
        self.scope.push(
            params![
                file,
                scope.local_id,
                scope.parent,
                scope.span.start_byte,
                scope.span.end_byte
            ],
            grouped,
        )
    }

    pub(super) fn flush(&mut self) -> Result<()> {
        self.program.flush()?;
        self.binding.flush()?;
        self.usage.flush()
    }
}

// A single insert and its grouped variant must agree on column order and width.
pub(super) struct Insert<'conn> {
    sql: &'static str,
    width: usize,
    single: Plan<'conn>,
    batch: Option<Plan<'conn>>,
    rows: usize,
}

impl<'conn> Insert<'conn> {
    fn new(budget: &Rc<Budget<'conn>>, sql: &'static str, width: usize) -> Result<Self> {
        let single = budget.prepare(&format!("{sql} VALUES ({})", vec!["?"; width].join(",")))?;
        Ok(Self {
            sql,
            width,
            single,
            batch: None,
            rows: 0,
        })
    }

    fn prepare_batch(&self, budget: &Rc<Budget<'conn>>) -> Result<Plan<'conn>> {
        let tuple = format!("({})", vec!["?"; self.width].join(","));
        let values = vec![tuple; BATCH_ROWS].join(",");
        // Clearing bindings after execution leaves NULL file IDs in unused slots.
        budget.prepare(&format!(
            "WITH batch AS (VALUES {values}) {} SELECT * FROM batch WHERE column1 IS NOT NULL",
            self.sql
        ))
    }

    pub(super) fn push(&mut self, row: &[&dyn ToSql], grouped: bool) -> Result<()> {
        if row.len() != self.width {
            return Err(Error::operation("invalid number of fact columns"));
        }
        if grouped && let Some(batch) = &mut self.batch {
            batch.bind_row(self.rows * self.width, row)?;
            self.rows += 1;
            if self.rows == BATCH_ROWS {
                self.flush()?;
            }
            return Ok(());
        }
        self.single.execute(row)
    }

    pub(super) fn flush(&mut self) -> Result<()> {
        if self.rows > 0
            && let Some(batch) = &self.batch
        {
            self.rows = 0;
            batch.run(|s| s.raw_execute())?;
        }
        Ok(())
    }
}
