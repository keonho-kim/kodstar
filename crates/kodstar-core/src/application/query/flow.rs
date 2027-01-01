// Purpose: Project one linked function into compact return, field and control dependencies.
// Pattern: Query projection.
// Usage: The inspect flow view pins the same SQLite generation as the selected symbol.
// Related: crates/kodstar-core/src/application/query/graph.rs, crates/kodstar-core/src/domain/program.rs.

use super::graph::Graph;
use crate::domain::{
    program::{Control, Program, Store, Summary},
    results::{QueryRow, QuerySink},
};
use crate::{Error, Result};
use prost::Message;
use rusqlite::OptionalExtension;
use std::collections::BTreeSet;

impl Graph<'_, '_> {
    pub(super) fn flow(&mut self, id: i64) -> Result<()> {
        self.cancel.check()?;
        let row = self
            .connection
            .query_row(
                "SELECT s.line,p.body,t.outputs FROM symbols_rows s JOIN program_ir p
             ON p.file_id=s.file_id AND p.local_id=s.local_id
             JOIN function_summary t ON t.id=s.id WHERE s.id=?1",
                [id],
                |r| {
                    Ok((
                        r.get::<_, u32>(0)?,
                        r.get::<_, Vec<u8>>(1)?,
                        r.get::<_, Vec<u8>>(2)?,
                    ))
                },
            )
            .optional()?;
        let Some((line, ir, outputs)) = row else {
            return self.declared_flow(id);
        };
        let program = Program::read(&ir)?;
        let summary: Summary = Summary::decode(outputs.as_slice())
            .map_err(|e| Error::caused_by("read return summary", e))?;
        let mut partial =
            summary.partial || summary.effects.iter().any(|e| !e.origin.needs.is_empty());
        let slots = summary
            .effects
            .iter()
            .filter(|e| e.port.is_empty() && e.origin.needs.is_empty())
            .map(|e| e.origin.slot as usize)
            .collect::<BTreeSet<_>>();
        let returns = slots
            .into_iter()
            .filter_map(|i| program.params.get(i).cloned())
            .collect();
        self.sink.row(&QueryRow::Flow {
            kind: "return",
            line,
            target: "return".into(),
            inputs: returns,
        })?;
        self.summary.result_count += 1;
        let stores = program.stores.iter().flat_map(|s| s.2.iter());
        let calls = crate::application::analysis::graph::sites::Block::default().bindings(
            self.connection,
            id,
            &BTreeSet::new(),
            stores,
            program.arguments,
            None,
        )?;
        for Store(at, target, values) in program.stores {
            self.cancel.check()?;
            if super::reached(self.limit, self.summary) {
                break;
            }
            let mut inputs = BTreeSet::new();
            let terms = values
                .into_iter()
                .map(|t| (String::new(), t))
                .collect::<Vec<_>>();
            let deps = crate::application::analysis::graph::rules::tabulate(&terms, &calls);
            partial |= deps.partial;
            for effect in deps.effects {
                if !effect.origin.needs.is_empty() {
                    partial = true;
                    continue;
                }
                if let Some(param) = program.params.get(effect.origin.slot as usize) {
                    inputs.insert(param.clone());
                }
            }
            self.sink.row(&QueryRow::Flow {
                kind: "write",
                line: line.saturating_add(at),
                target,
                inputs: inputs.into_iter().collect(),
            })?;
            self.summary.result_count += 1;
        }
        for Control(condition, dependent) in program.controls {
            self.cancel.check()?;
            if super::reached(self.limit, self.summary) {
                break;
            }
            self.sink.row(&QueryRow::Flow {
                kind: "control",
                line: line.saturating_add(condition),
                target: line.saturating_add(dependent).to_string(),
                inputs: vec![],
            })?;
            self.summary.result_count += 1;
        }
        if partial {
            self.summary.complete = false;
            self.summary.reasons.push("flow_partial");
        }
        Ok(())
    }
    // A schema or reactive cell exposes dependencies without inventing
    // an executable CFG. Missing targets remain visible as a partial flow.
    fn declared_flow(&mut self, id: i64) -> Result<()> {
        let selected=self.connection.query_row(
            "SELECT s.line,n.value,lang.value IN ('javascript','typescript') FROM symbols_rows s
             JOIN atoms n ON n.id=s.name JOIN atoms lang ON lang.id=s.language
             WHERE s.id=?1 AND s.local_id<>0 AND
             (lang.value IN ('protobuf','graphql','sql','openapi','css') OR
              (lang.value IN ('javascript','typescript')
                AND s.kind_value=(SELECT id FROM atoms WHERE value='field')
                AND s.signature IN (SELECT id FROM atoms WHERE value IN ('state','derived','setter','context','schema'))))",
             [id],|r|Ok((r.get::<_,u32>(0)?,r.get::<_,String>(1)?,r.get::<_,bool>(2)?))).optional()?;
        let Some((line, target, reactive)) = selected else {
            self.summary.complete = false;
            self.summary.reasons.push("flow_unavailable");
            return Ok(());
        };
        let mut deps = self.connection.prepare(
            "SELECT DISTINCT d.id,n.value FROM facts_rows f
             LEFT JOIN graph_edges e ON e.source_id=f.source_id AND e.fact_id=f.id
             LEFT JOIN symbols_rows d ON d.id=e.target_id LEFT JOIN atoms n ON n.id=d.name
             WHERE f.source_id=?1 AND f.relation=(SELECT id FROM atoms WHERE value='depends_on')
             ORDER BY n.value,d.id LIMIT 257",
        )?;
        let mut inputs = Vec::new();
        let mut partial = false;
        let mut rows = deps.query([id])?;
        while let Some(row) = rows.next()? {
            self.cancel.check()?;
            if inputs.len() >= 256 {
                self.summary.truncate("result_limit");
                break;
            }
            if let Some(target) = row.get::<_, Option<i64>>(0)? {
                self.sink.symbol(target)?;
                inputs.push(row.get(1)?);
            } else {
                partial = true;
            }
        }
        if partial {
            self.summary.complete = false;
            self.summary.reasons.push("flow_partial");
        }
        self.sink.row(&QueryRow::Flow {
            kind: if reactive { "state" } else { "contract" },
            line,
            target,
            inputs,
        })?;
        self.summary.result_count += 1;
        Ok(())
    }
}
