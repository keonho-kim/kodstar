// Purpose: Represent balanced call sites, field projections and path conditions in a local program.
// Pattern: Sparse Protobuf transfer relations.
// Usage: Syntax workers produce programs, the linker tabulates visible effects and inspect reads them.
// Related: crates/kodstar-core/src/infrastructure/parse/program.rs, crates/kodstar-core/src/application/analysis/graph/rules.rs.

use prost::Message;
pub(crate) mod predicate;
use predicate::Guard;

/// A frame is entered at one source offset. Exiting it must match both
/// the actual argument projection and the requested result port.
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Message, salsa::SalsaValue)]
pub(crate) struct Frame {
    #[prost(uint32, tag = "1")]
    pub site: u32,
    #[prost(uint32, tag = "2")]
    pub slot: u32,
    #[prost(string, tag = "3")]
    pub supplied: String,
    /// Empty for a return. Otherwise the written formal slot and subpath.
    #[prost(string, tag = "4")]
    pub port: String,
    #[prost(bool, tag = "5")]
    pub preserve: bool,
    #[prost(uint32, tag = "6")]
    pub environment: u32,
    /// Projection of the result consumed before the next invocation.
    #[prost(string, tag = "7")]
    pub load: String,
}

/// One copy per evaluated call site, regardless of the number of incoming facts.
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Message, salsa::SalsaValue)]
pub(crate) struct Arguments {
    #[prost(message, repeated, tag = "1")]
    pub known: Vec<Guard>,
    /// Pairs of a callee formal and the caller formal supplying it.
    #[prost(uint32, repeated, tag = "2")]
    pub forwarded: Vec<u32>,
    /// Pairs of the argument position and its resolved reference site.
    #[prost(uint32, repeated, tag = "3")]
    pub references: Vec<u32>,
    /// Strong stores hide the same fields of an incoming aggregate.
    #[prost(message, repeated, tag = "4")]
    pub masked: Vec<Projection>,
    #[prost(message, repeated, tag = "5")]
    pub keywords: Vec<Projection>,
    /// Actual parameter and the call which supplies its constant.
    #[prost(uint32, repeated, tag = "6")]
    pub producers: Vec<u32>,
    #[prost(message, repeated, tag = "7")]
    pub inline: Vec<LocalFunction>,
}

#[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Message, salsa::SalsaValue)]
pub(crate) struct LocalFunction {
    #[prost(uint32, tag = "1")]
    pub position: u32,
    #[prost(uint32, repeated, tag = "2")]
    pub inputs: Vec<u32>,
}

#[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Message, salsa::SalsaValue)]
pub(crate) struct Projection(
    #[prost(uint32, tag = "1")] pub u32,
    #[prost(string, tag = "2")] pub String,
);

#[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Message, salsa::SalsaValue)]
pub(crate) struct Transfer {
    #[prost(uint32, tag = "1")]
    pub input: u32,
    #[prost(string, tag = "2")]
    pub field: String,
    /// In evaluation order, including repeated uses of a nested callee.
    #[prost(message, repeated, tag = "3")]
    pub through: Vec<Frame>,
    #[prost(message, repeated, tag = "4")]
    pub guards: Vec<Guard>,
    #[prost(message, repeated, tag = "5")]
    pub needs: Vec<Callback>,
    /// Field of an aggregate return constructed by this procedure.
    #[prost(string, tag = "6")]
    pub output: String,
}

#[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Message)]
pub(crate) struct Store(
    #[prost(uint32, tag = "1")] pub u32,
    #[prost(string, tag = "2")] pub String,
    #[prost(message, repeated, tag = "3")] pub Vec<Transfer>,
);

/// Condition and dependent statement lines, relative to the declaration.
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Message)]
pub(crate) struct Control(
    #[prost(uint32, tag = "1")] pub u32,
    #[prost(uint32, tag = "2")] pub u32,
);

#[derive(Clone, PartialEq, Eq, Message)]
pub(crate) struct Program {
    #[prost(string, repeated, tag = "1")]
    pub params: Vec<String>,
    #[prost(message, repeated, tag = "2")]
    pub returns: Vec<Transfer>,
    #[prost(message, repeated, tag = "3")]
    pub controls: Vec<Control>,
    #[prost(message, repeated, tag = "4")]
    pub stores: Vec<Store>,
    #[prost(bool, tag = "5")]
    pub partial: bool,
    #[prost(string, repeated, tag = "6")]
    pub overwritten: Vec<String>,
    /// Stores reaching the synthetic exit. Earlier overwritten writes remain visible in the local trace.
    #[prost(message, repeated, tag = "7")]
    pub exit_stores: Vec<Store>,
    #[prost(message, repeated, tag = "8")]
    pub arguments: Vec<Arguments>,
    #[prost(message, repeated, tag = "9")]
    pub relays: Vec<Relay>,
    #[prost(bytes = "vec", tag = "10")]
    pub constant: Vec<u8>,
    #[prost(uint32, optional, tag = "11")]
    pub producer: Option<u32>,
}

/// A procedure may export a write without reading the updated object itself.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Message, salsa::SalsaValue)]
pub(crate) struct Relay {
    #[prost(uint32, tag = "1")]
    pub site: u32,
    #[prost(uint32, tag = "2")]
    pub environment: u32,
    #[prost(bool, tag = "3")]
    pub definite: bool,
}

/// A projected input and its surviving subpath in the returned aggregate.
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Message, salsa::SalsaValue)]
pub(crate) struct Origin {
    #[prost(uint32, tag = "1")]
    pub slot: u32,
    #[prost(string, tag = "2")]
    pub field: String,
    #[prost(message, repeated, tag = "3")]
    pub guards: Vec<Guard>,
    #[prost(string, tag = "4")]
    pub produced: String,
    #[prost(message, repeated, tag = "5")]
    pub needs: Vec<Callback>,
}

#[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Message, salsa::SalsaValue)]
pub(crate) struct Effect {
    #[prost(string, tag = "1")]
    pub port: String,
    #[prost(message, required, tag = "2")]
    pub origin: Origin,
}

#[derive(Clone, PartialEq, Eq, Message, salsa::SalsaValue)]
pub(crate) struct Summary {
    #[prost(message, repeated, tag = "1")]
    pub effects: Vec<Effect>,
    #[prost(bool, tag = "2")]
    pub partial: bool,
    #[prost(string, repeated, tag = "3")]
    pub overwritten: Vec<String>,
    #[prost(bytes = "vec", tag = "4")]
    pub constant: Vec<u8>,
}

impl Program {
    pub fn transfers_mut(&mut self) -> impl Iterator<Item = &mut Transfer> {
        self.returns.iter_mut().chain(
            self.stores
                .iter_mut()
                .chain(&mut self.exit_stores)
                .flat_map(|s| &mut s.2),
        )
    }

    /// Read the internal message only after checking all local indices. An
    /// out-of-range frame must not turn into a missing data dependency.
    pub fn read(bytes: &[u8]) -> crate::Result<Self> {
        let p = Self::decode(bytes).map_err(|e| crate::Error::caused_by("decode local flow", e))?;
        let invalid = p
            .returns
            .iter()
            .chain(p.stores.iter().chain(&p.exit_stores).flat_map(|s| &s.2))
            .any(|t| {
                t.input as usize >= p.params.len()
                    || t.through
                        .iter()
                        .any(|f| f.environment as usize > p.arguments.len())
            });
        if invalid
            || p.relays
                .iter()
                .any(|r| r.environment == 0 || r.environment as usize > p.arguments.len())
        {
            return Err(crate::Error::operation("invalid local program index"));
        }
        Ok(p)
    }

    pub fn port(&self, name: &str) -> Option<String> {
        if name.starts_with('*') && name.contains('.') {
            return self.port(name.trim_start_matches('*'));
        }
        if let Some(ptr) = name.strip_prefix('*') {
            self.params
                .iter()
                .position(|p| p == ptr)
                .map(|n| format!("{n}.*"))
        } else {
            name.split_once('.').and_then(|(root, tail)| {
                self.params
                    .iter()
                    .position(|p| p == root)
                    .map(|n| format!("{n}.{tail}"))
            })
        }
    }
    pub fn exports(&self) -> impl Iterator<Item = (String, &Transfer)> {
        let writes = self
            .exit_stores
            .iter()
            .flat_map(|Store(_, port, values)| values.iter().map(move |v| (port.clone(), v)));
        self.returns
            .iter()
            .map(|term| (String::new(), term))
            .chain(writes)
    }
}

impl Transfer {
    pub fn cost(&self) -> usize {
        120 + self.output.len()
            + self.field.len()
            + self.guards.len() * 64
            + self.needs.len() * 8
            + self
                .through
                .iter()
                .map(|frame| 112 + frame.port.len() + frame.supplied.len() + frame.load.len())
                .sum::<usize>()
    }
}

/// A callback result depends on a particular input of the supplied function.
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Message, salsa::SalsaValue)]
pub(crate) struct Callback {
    #[prost(uint32, tag = "1")]
    pub parameter: u32,
    #[prost(uint32, tag = "2")]
    pub argument: u32,
}
