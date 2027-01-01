// Purpose: qualified import bindings and aliases.
// Pattern: Simple Module.
// Usage: The import dispatcher delegates this language syntax.
// Related: crates/kodstar-core/src/infrastructure/parse/imports.rs.

use crate::domain::diagnostics::Result;
use crate::infrastructure::parse::imports::Imports;
use crate::infrastructure::parse::{span, text};
use tree_sitter::Node;

impl Imports<'_> {
    pub(in crate::infrastructure::parse) fn qualified(
        &mut self,
        node: Node<'_>,
        separator: char,
    ) -> Result<()> {
        let mut raw = text(node, self.source).trim().trim_end_matches(';').trim();
        let mut children = node.walk();
        if node.kind() == "import_declaration"
            && node.children(&mut children).any(|n| n.kind() == "module")
            && let Some(module) = node.named_child(0)
        {
            // A Java module import introduces no local binding for the
            // module's last path component.
            return self.bind("", text(module, self.source), None, span(node));
        }
        if node.kind() == "using_directive"
            && !node
                .children(&mut children)
                .any(|n| matches!(n.kind(), "static" | "="))
            && let Some(namespace) = node.named_children(&mut children).find(|n| !n.is_extra())
        {
            // A qualified namespace imports all its types. Splitting at the
            // last dot incorrectly turns it into an alias for a single type.
            let name = text(namespace, self.source).trim();
            return self.bind(
                "*",
                name.strip_prefix("global::").unwrap_or(name),
                Some("*"),
                span(node),
            );
        }
        for keyword in ["global ", "import ", "using ", "use ", "static "] {
            raw = raw.strip_prefix(keyword).unwrap_or(raw).trim();
        }
        let (raw, alias) = raw
            .split_once(" as ")
            .map_or((raw, None), |(path, name)| (path, Some(name.trim())));
        let (alias, raw) = raw.split_once('=').map_or((alias, raw), |(name, path)| {
            (Some(name.trim()), path.trim())
        });
        let (module, name) = raw.rsplit_once(separator).unwrap_or((raw, "*"));
        if node.kind() == "using_directive"
            && text(node, self.source)
                .split_whitespace()
                .any(|s| s == "static")
        {
            return self.bind("*", module, Some(name), span(node));
        }
        self.bind(alias.unwrap_or(name), module, Some(name), span(node))
    }
}
