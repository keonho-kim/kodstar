// Purpose: Resolve SQL relation names in query scope without retaining literals.
// Pattern: AST visitor.
// Usage: SQL files and constant database arguments share relation extraction.
// Related: crates/kodstar-core/src/infrastructure/formats/contracts.rs, crates/kodstar-core/src/infrastructure/parse/contracts.rs.

mod dialect;

use super::{Contract, Error, Result, SymbolKind};
use crate::domain::semantic::Space;
use sqlparser::{
    ast::{ObjectName, Query, Spanned, Statement, Visit, Visitor},
    dialect::GenericDialect,
    parser::Parser,
    tokenizer::{Token, Tokenizer},
};
use std::{collections::BTreeSet, ops::ControlFlow};

struct Names<'a, F> {
    declaration: Option<&'a ObjectName>,
    scopes: Vec<BTreeSet<String>>,
    emit: F,
}

fn canonical(mut key: String) -> String {
    if !key.contains(['"', '\x60', '[']) {
        key.make_ascii_lowercase();
    }
    key
}

impl<F: FnMut(bool, String, &ObjectName) -> Result<()>> Visitor for Names<'_, F> {
    type Break = Box<Error>;
    fn pre_visit_query(&mut self, query: &Query) -> ControlFlow<Self::Break> {
        self.scopes.push(
            query
                .with
                .iter()
                .flat_map(|w| w.cte_tables.iter())
                .map(|cte| canonical(cte.alias.name.to_string()))
                .collect(),
        );
        ControlFlow::Continue(())
    }
    fn post_visit_query(&mut self, _: &Query) -> ControlFlow<Self::Break> {
        self.scopes.pop();
        ControlFlow::Continue(())
    }
    fn pre_visit_relation(&mut self, relation: &ObjectName) -> ControlFlow<Self::Break> {
        let key = canonical(relation.to_string());
        if self.scopes.iter().rev().any(|s| s.contains(&key)) {
            return ControlFlow::Continue(());
        }
        if key.len() > 256
            || !key
                .chars()
                .all(|c| c.is_alphanumeric() || " -_.$\"\x60[]".contains(c))
        {
            return ControlFlow::Break(Box::new(Error::input(
                "parse_failed",
                "unsupported SQL relation name",
                None,
            )));
        }
        let declared = self.declaration.is_some_and(|x| std::ptr::eq(x, relation));
        match (self.emit)(declared, key, relation) {
            Ok(()) => ControlFlow::Continue(()),
            Err(e) => ControlFlow::Break(Box::new(e)),
        }
    }
}

pub(crate) fn relations(
    text: &str,
    mut emit: impl FnMut(usize, bool, String, usize, usize) -> Result<()>,
) -> Result<()> {
    let fail = || Error::input("parse_failed", "unsupported or invalid SQL statement", None);
    let dialect = GenericDialect {};
    let tokens = Tokenizer::new(&dialect, text)
        .tokenize_with_location()
        .map_err(|_| fail())?;
    let parse = |tokens: Vec<sqlparser::tokenizer::TokenWithSpan>| {
        // Left-associative chains can produce deep visitor and destructor stacks
        // even when the parser itself never reaches its recursion guard.
        let mut operators = 0;
        for t in &tokens {
            match t.token {
                Token::SemiColon | Token::Comma => operators = 0,
                Token::Whitespace(_) | Token::Number(..) => {}
                _ => operators += 1,
            }
            if operators > 384 {
                return Err(Error::input(
                    "parse_failed",
                    "SQL expression exceeds analysis depth",
                    None,
                ));
            }
        }
        Parser::new(&dialect)
            .with_recursion_limit(32)
            .with_tokens_with_locations(tokens)
            .parse_statements()
            .map_err(|_| fail())
    };
    let statements = parse(tokens).or_else(|_| {
        let raw = Tokenizer::new(&dialect, text)
            .tokenize_with_location()
            .map_err(|_| fail())?;
        parse(dialect::project(raw).ok_or_else(fail)?)
    })?;
    let starts: Vec<_> = std::iter::once(0)
        .chain(memchr::memchr_iter(b'\n', text.as_bytes()).map(|i| i + 1))
        .collect();
    for (index, stmt) in statements.iter().enumerate() {
        let declaration = match stmt {
            Statement::CreateTable(create) => Some(&create.name),
            Statement::CreateView(view) => Some(&view.name),
            _ => None,
        };
        let mut names = Names {
            declaration,
            scopes: Vec::new(),
            emit: |declared, key: String, obj: &ObjectName| {
                let pos = obj.span().start;
                let line = *starts
                    .get((pos.line as usize).saturating_sub(1))
                    .ok_or_else(fail)?;
                let col = pos.column.saturating_sub(1) as usize;
                let rest = &text[line..];
                let start = line
                    + if rest.as_bytes().get(..col).is_some_and(|x| x.is_ascii()) {
                        col
                    } else {
                        rest.char_indices().nth(col).ok_or_else(fail)?.0
                    };
                let len = key.len();
                emit(index, declared, key, start, len)
            },
        };
        if let ControlFlow::Break(e) = stmt.visit(&mut names) {
            return Err(*e);
        }
    }
    Ok(())
}

impl Contract<'_> {
    pub(super) fn sql(&mut self) -> Result<()> {
        let mut owner = None;
        relations(self.source, |statement, declared, key, start, len| {
            let span = self.lines.span(start, start + len);
            if declared {
                let id = self.define(&key, Space::Sql.key(&key), SymbolKind::Type, span)?;
                owner = Some((statement, id));
                Ok(())
            } else {
                let from = owner
                    .filter(|(i, _)| *i == statement)
                    .map_or(0, |(_, id)| id);
                self.reference(from, Space::Sql.key(&key), span)
            }
        })
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn quoted_ddl_in_anonymous_blocks_keeps_original_locations() -> crate::Result<()> {
        let sql = r#"CREATE TABLE "order-line" (key INT);
DO $$ BEGIN
 ALTER TABLE "order-line" ALTER COLUMN key SET NOT NULL;
END $$;"#;
        let mut found = Vec::new();
        super::relations(sql, |_, declared, key, start, len| {
            assert_eq!(&sql[start..start + len], key);
            found.push((declared, key, start));
            Ok(())
        })?;
        assert_eq!(found.len(), 2);
        assert!(found[0].0 && !found[1].0);
        assert!(found[1].2 > found[0].2);
        Ok(())
    }
}
