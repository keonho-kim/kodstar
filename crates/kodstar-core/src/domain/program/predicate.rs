// Purpose: Instantiate constraints on values entering a procedure.
// Pattern: Distributive predicate transformers over a finite constant domain.
// Usage: CFG edges and interprocedural summaries use the same entailment and contradiction checks.
// Related: crates/kodstar-core/src/domain/program.rs, crates/kodstar-core/src/infrastructure/parse/program/constants.rs.

use prost::Message;

/// Bit mask over less, equal, greater. Comparisons are complemented on false edges.
pub(crate) const LESS: u32 = 1;
pub(crate) const EQUAL: u32 = 2;
pub(crate) const GREATER: u32 = 4;

#[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Message, salsa::SalsaValue)]
pub(crate) struct Guard {
    #[prost(uint32, tag = "1")]
    pub slot: u32,
    #[prost(uint32, tag = "2")]
    pub mask: u32,
    /// Tagged Boolean, sign-adjusted big-endian integer or text digest.
    #[prost(bytes = "vec", tag = "3")]
    pub value: Vec<u8>,
    /// Before linking a predicate can refer to a producer site instead of a formal.
    #[prost(uint32, optional, tag = "4")]
    pub producer: Option<u32>,
}

impl Guard {
    pub fn conflicts(&self, other: &Self) -> bool {
        if self.slot != other.slot
            || self.producer != other.producer
            || self.value.first() != other.value.first()
        {
            return false;
        }
        if self.value == other.value {
            return self.mask & other.mask == 0;
        }
        // Strings are equality-only. No ordering on a digest is observable.
        if self.mask == EQUAL || other.mask == EQUAL {
            let (expected, actual) = if self.mask == EQUAL {
                (other, self)
            } else {
                (self, other)
            };
            let bit = if actual.value < expected.value {
                LESS
            } else {
                GREATER
            };
            return expected.mask & bit == 0;
        }
        let (smaller, larger) = if self.value < other.value {
            (self, other)
        } else {
            (other, self)
        };
        (smaller.mask & GREATER == 0) && (larger.mask & LESS == 0)
    }
}
