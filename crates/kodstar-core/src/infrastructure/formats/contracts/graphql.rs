// Purpose: Match GraphQL root selections to schema fields, preserving operation boundaries.
// Pattern: Adapter.
// Usage: Contract::graphql handles a schema or operation document.
// Related: crates/kodstar-core/src/infrastructure/formats/contracts.rs.

use super::{Contract, Error, Result, SymbolKind};
use crate::domain::semantic::Space;
use apollo_parser::{
    Parser,
    cst::{CstNode, Definition, Selection},
};

impl Contract<'_> {
    pub(super) fn graphql(&mut self) -> Result<()> {
        let mut tree = Parser::new(self.source)
            .recursion_limit(64)
            .token_limit(131072)
            .parse();
        // Some schema dialects allow descriptions on root operation mappings.
        // Mask only those strings and retain the source byte coordinates.
        if tree.errors().next().is_some() {
            use apollo_parser::{Lexer, TokenKind};
            let (tokens, errors) = Lexer::new(self.source).with_limit(131072).lex();
            if errors.is_empty() {
                let tokens = tokens
                    .into_iter()
                    .filter(|t| !matches!(t.kind(), TokenKind::Whitespace | TokenKind::Comment))
                    .collect::<Vec<_>>();
                let mut schema = false;
                let mut depth = 0usize;
                let mut projected = None;
                for (i, t) in tokens.iter().enumerate() {
                    match t.data() {
                        "{" => {
                            if depth == 0 {
                                schema = i > 0 && tokens[i - 1].data() == "schema";
                            }
                            depth += 1;
                        }
                        "}" => depth = depth.saturating_sub(1),
                        _ if schema
                            && depth == 1
                            && t.kind() == TokenKind::StringValue
                            && tokens.get(i + 1).is_some_and(|n| {
                                matches!(n.data(), "query" | "mutation" | "subscription")
                            })
                            && tokens.get(i + 2).is_some_and(|n| n.data() == ":") =>
                        {
                            let text = projected.get_or_insert_with(|| self.source.to_owned());
                            let start = t.index();
                            text.replace_range(
                                start..start + t.data().len(),
                                &" ".repeat(t.data().len()),
                            );
                        }
                        _ => {}
                    }
                }
                if let Some(source) = projected {
                    tree = Parser::new(&source)
                        .recursion_limit(64)
                        .token_limit(131072)
                        .parse();
                }
            }
        }
        if tree.errors().next().is_some() {
            return Err(Error::input(
                "parse_failed",
                "invalid GraphQL document",
                None,
            ));
        }
        let mut roots = std::collections::BTreeMap::new();
        for def in tree.document().definitions() {
            if let Definition::SchemaDefinition(schema) = def {
                for mapping in schema.root_operation_type_definitions() {
                    if let Some(op) = mapping.operation_type()
                        && let Some(name) = mapping.named_type().and_then(|t| t.name())
                    {
                        roots.insert(op.syntax().to_string(), name.text().to_string());
                    }
                }
            }
        }
        for def in tree.document().definitions() {
            self.cancel.check()?;
            let range = def.syntax().text_range();
            let span = self.lines.span(range.start().into(), range.end().into());
            match def {
                Definition::ObjectTypeDefinition(ty) => {
                    let Some(name) = ty.name() else { continue };
                    let ty_name = name.text();
                    self.define(
                        &ty_name,
                        Space::GraphType.key(ty_name.to_string()),
                        SymbolKind::Type,
                        span,
                    )?;
                    for field in ty
                        .fields_definition()
                        .into_iter()
                        .flat_map(|fields| fields.field_definitions())
                    {
                        let Some(field_name) = field.name() else {
                            continue;
                        };
                        let range = field.syntax().text_range();
                        let span = self.lines.span(range.start().into(), range.end().into());
                        let key = format!("{ty_name}.{}", field_name.text());
                        let id = self.define(
                            &field_name.text(),
                            Space::GraphField.key(&key),
                            SymbolKind::Field,
                            span,
                        )?;
                        self.reference(id, Space::Resolver.key(&key), span)?;
                    }
                }
                Definition::OperationDefinition(op) => {
                    let operation = op.operation_type().map(|t| t.syntax().to_string());
                    let kind = operation.as_deref().unwrap_or("query");
                    let root = roots.get(kind).map(String::as_str).unwrap_or(match kind {
                        "mutation" => "Mutation",
                        "subscription" => "Subscription",
                        _ => "Query",
                    });
                    let from = if let Some(name) = op.name() {
                        self.define(
                            &name.text(),
                            Space::Operation.key(name.text().to_string()),
                            SymbolKind::Function,
                            span,
                        )?
                    } else {
                        0
                    };
                    for select in op.selection_set().into_iter().flat_map(|s| s.selections()) {
                        if let Selection::Field(field) = select
                            && let Some(name) = field.name()
                        {
                            let range = name.syntax().text_range();
                            self.reference(
                                from,
                                Space::GraphField.key(format!("{root}.{}", name.text())),
                                self.lines.span(range.start().into(), range.end().into()),
                            )?;
                        }
                    }
                }
                _ => {}
            }
        }
        Ok(())
    }
}
