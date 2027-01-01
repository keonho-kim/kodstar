// Purpose: cxx import syntax and binding facts.
// Pattern: Simple Module.
// Usage: The common import dispatcher selects this language.
// Related: crates/kodstar-core/src/infrastructure/parse/imports.rs.

use crate::domain::diagnostics::Result;
use crate::infrastructure::parse::imports::Imports;
use crate::infrastructure::parse::{span, text};
use tree_sitter::Node;

impl Imports<'_> {
    pub(in crate::infrastructure::parse) fn cxx(&mut self, node: Node<'_>) -> Result<()> {
        let path = if node.kind() == "preproc_call" {
            if !node
                .child_by_field_name("directive")
                .is_some_and(|d| text(d, self.source).trim_start_matches('#').trim() == "import")
            {
                return Ok(());
            }
            node.child_by_field_name("argument")
        } else {
            node.child_by_field_name("path")
        };
        if let Some(path) = path {
            let spelling = text(path, self.source).trim_ascii();
            // Preserve angle brackets: only quoted includes search the
            // directory of the including file before configured roots.
            let name = spelling
                .strip_prefix('"')
                .and_then(|s| s.strip_suffix('"'))
                .unwrap_or(spelling);
            self.binding_kind = Some("include");
            self.bind("*", &format!("@include:{name}"), None, span(path))?;
        }
        Ok(())
    }
}
