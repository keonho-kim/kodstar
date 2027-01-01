// Purpose: 전처리 계약에서 확인한 정적 효과와 명시적인 피연산자만 표현한다.
// Pattern: Tagged Union.
// Usage: native 전개기가 만들고 관계 조회가 해당 호출 위치에 첨부한다.
// Related: crates/kodstar-core/src/infrastructure/parse/cxx/preprocessor/effects.rs, crates/kodstar-core/src/domain/results.rs.

/// Static effects describe the invocation under a recognized header or
/// definition. They do not prove that a configuration or code path runs.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum MacroEffect {
    RegisterTest {
        framework: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        fixture: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        suite: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        variant: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        type_arguments: Option<usize>,
    },
    MockMethod {
        name: String,
    },
    Matcher {
        name: String,
    },
    StripReferenceAndConst {
        operand: String,
    },
    RegisterListener {
        listener: String,
    },
    TestSection {
        role: String,
    },
    CheckedBranch {
        when_true: bool,
    },
    Benchmark,
    CallingConvention {
        api: String,
        pointer: bool,
    },
    PlatformType {
        name: String,
    },
    ImportDeclaration,
    DeclarationModifier {
        name: String,
    },
    LoopParameter,
    QueueHead {
        name: String,
        element: String,
    },
    QueueEntry {
        element: String,
    },
    QueueIteration {
        link: String,
    },
    StackType {
        element: String,
        declares: bool,
    },
    ExceptionRegion,
    ExceptionHandler {
        #[serde(skip_serializing_if = "Option::is_none")]
        call: Option<String>,
    },
    ForwardStatement {
        #[serde(skip_serializing_if = "Option::is_none")]
        call: Option<String>,
    },
}
