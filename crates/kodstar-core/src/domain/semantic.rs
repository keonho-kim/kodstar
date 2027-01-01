// Purpose: Define the language-neutral identities and edges shared by code and contract adapters.
// Pattern: Typed semantic facts lowered to the project's existing streaming index protocol.
// Usage: Producers and consumers select a namespace here. Only the resolver interprets stored keys.
// Related: crates/kodstar-core/src/domain/facts.rs, crates/kodstar-core/src/application/analysis/resolve/semantic.rs.

use super::{
    facts::{Binding, Fact, SyntaxUse},
    relations::RelationKind,
    source::SourceSpan,
};

pub(crate) const PROVIDER: &str = "contract_provider";

// Use a single registry for both the writer and the reader. A newly
// supported namespace cannot produce unparseable keys.
macro_rules! spaces {
    ($($variant:ident => $name:literal),+ $(,)?)=>{
        #[derive(Clone,Copy,Debug,PartialEq,Eq)]
        pub(crate) enum Space { $($variant),+ }
        impl Space {
            fn name(self)->&'static str {match self{$(Self::$variant=>$name),+}}
            fn parse(name:&str)->Option<Self>{
                match name{$($name=>Some(Self::$variant),)+ _=>None}
            }
        }
    }
}
spaces! {
    Api=>"http",
    ApiPattern=>"request-pattern",
    Handler=>"handler",
    Service=>"di",
    Topic=>"queue",
    Sql=>"sql",
    Message=>"proto",
    Rpc=>"rpc",
    Grpc=>"grpc",
    GraphType=>"graphql-type",
    GraphField=>"graphql",
    Operation=>"operation",
    Resolver=>"resolver",
    Layout=>"layout",
    Load=>"load",
    Token=>"token",
    Context=>"context",
    Channel=>"channel",
    Prop=>"prop",
    Navigation=>"navigation",
}
impl Space {
    pub fn key(self, name: impl Into<String>) -> Key {
        Key {
            space: self,
            name: name.into(),
        }
    }
}

pub(crate) struct Key {
    pub space: Space,
    pub name: String,
}

fn provide(name: String, owner: u32, span: SourceSpan) -> Fact {
    Fact::Binding(Binding {
        scope: 0,
        name,
        target: Some(owner),
        module: None,
        imported_name: None,
        type_name: None,
        kind: PROVIDER,
        span,
    })
}

impl Key {
    pub fn qualified(&self) -> String {
        format!("{}:{}", self.space.name(), self.name)
    }
    pub fn stored(&self) -> String {
        format!("@contract:{}:{}", self.space.name(), self.name)
    }
    pub fn provider(&self, owner: u32, span: SourceSpan) -> Fact {
        provide(self.stored(), owner, span)
    }
    pub fn usage(&self, owner: u32, scope: u32, span: SourceSpan, condition: Option<&str>) -> Fact {
        Fact::Use(SyntaxUse {
            source: owner,
            scope,
            expression: self.stored(),
            relation: RelationKind::DependsOn,
            span,
            condition: condition.map(str::to_owned),
            type_only: false,
        })
    }
    pub fn split(raw: &str) -> Option<(Space, &str)> {
        let (kind, value) = raw.strip_prefix("@contract:")?.split_once(':')?;
        Some((Space::parse(kind)?, value))
    }
}

/// A class, alias or factory is looked up in the registration's scope, not the consumer's.
pub(crate) enum Provider<'a> {
    Class(&'a str),
    Alias(&'a str),
    Factory(&'a str),
    Dynamic,
}

impl<'a> Provider<'a> {
    pub fn range(token: &str) -> (String, String) {
        (
            format!("@registration:{token}#"),
            format!("@registration:{token}$"),
        )
    }
    pub fn read(key: &'a str) -> Self {
        match key.split_once('#') {
            Some(("class", v)) => Self::Class(v),
            Some(("alias", v)) => Self::Alias(v),
            Some(("factory", v)) => Self::Factory(v),
            _ => Self::Dynamic,
        }
    }
    pub fn registration(&self, token: &str, owner: u32, span: SourceSpan) -> Fact {
        let (op, value) = match self {
            Self::Class(name) => ("class", *name),
            Self::Alias(name) => ("alias", *name),
            Self::Factory(name) => ("factory", *name),
            Self::Dynamic => ("unknown", ""),
        };
        provide(format!("@registration:{token}#{op}#{value}"), owner, span)
    }
}

/// Local dependency targets are allocated by the same syntax worker as the source.
/// Embedded-file and conditional merges rebase both ends together.
pub(crate) fn local(
    owner: u32,
    scope: u32,
    target: u32,
    relation: RelationKind,
    span: SourceSpan,
) -> Fact {
    Fact::Use(SyntaxUse {
        source: owner,
        scope,
        expression: format!("@local:{target}"),
        relation,
        span,
        condition: None,
        type_only: false,
    })
}
