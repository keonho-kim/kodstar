// Purpose: Capture one call environment for all facts crossing a call site.
// Pattern: Interned transfer context.
// Usage: Read transfers attach a shared environment index to each matched call frame.
// Related: crates/kodstar-core/src/domain/program.rs, crates/kodstar-core/src/application/analysis/graph/sites.rs.

use super::{Evaluation, Node, State, text};
use crate::domain::program::{Arguments, Projection};

impl Evaluation<'_> {
    pub(super) fn environment(&mut self, args: &mut [Node<'_>], s: &State) -> Option<u32> {
        let mut env = Arguments::default();
        for (i, arg) in args.iter_mut().enumerate() {
            let slot = i as u32;
            match arg.kind() {
                "keyword_argument" => {
                    let name = arg.child_by_field_name("name")?;
                    env.keywords
                        .push(Projection(slot, text(name, self.source).to_owned()));
                    *arg = arg.child_by_field_name("value")?;
                }
                "spread_element" | "list_splat" | "dictionary_splat" => return None,
                _ => {}
            }
            let name = text(*arg, self.source);
            if let Some(closure) = s.closure(*arg, self.source) {
                if let Some(local) = self.callback(closure, slot) {
                    env.inline.push(local);
                } else {
                    self.partial = true;
                }
            } else if let Some(actual) = s.formal(name) {
                env.forwarded.extend([slot + 1, actual + 1]);
            } else if let Some(value) = s.constants.evaluate(*arg, self.source, 0) {
                env.known.push(value.guard(slot));
            } else if let Some(producer) = s.producer(*arg, self.source, self.base) {
                env.producers.extend([slot, producer]);
            } else if matches!(
                arg.kind(),
                "identifier" | "simple_identifier" | "name" | "sym_lit" | "atom" | "var"
            ) {
                env.references
                    .extend([slot, (arg.start_byte() - self.base) as u32]);
            }
            if !s.definite.is_empty()
                && let Some(actual) = s.formal(name)
            {
                let prefix = format!("{actual}.");
                for field in s.definite.range(prefix.clone()..) {
                    let Some(field) = field.strip_prefix(&prefix) else {
                        break;
                    };
                    env.masked.push(Projection(slot, field.to_owned()));
                }
            }
        }
        if env == Arguments::default() {
            return Some(0);
        }
        // A back edge often reaches the same environment. Avoid a new state
        // merely because the traversal revisited a syntactic call.
        if let Some(i) = self
            .arguments
            .iter()
            .rev()
            .take(16)
            .position(|prior| prior == &env)
        {
            return Some((self.arguments.len() - i) as u32);
        }
        let cost = 152
            + env
                .inline
                .iter()
                .map(|c| c.inputs.len() * 4 + 32)
                .sum::<usize>()
            + 4 * (env.forwarded.len() + env.references.len() + env.producers.len())
            + env.known.len() * 64
            + env
                .masked
                .iter()
                .chain(&env.keywords)
                .map(|p| p.1.len() + 48)
                .sum::<usize>();
        self.bytes = self.bytes.checked_sub(cost)?;
        self.arguments.push(env);
        Some(self.arguments.len() as u32)
    }
}
