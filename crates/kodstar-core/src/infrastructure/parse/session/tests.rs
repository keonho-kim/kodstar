// Purpose: 파일 내 AST 재사용과 복수 AST·취소의 수명 경계 검증.
// Pattern: Unit Test.
// Usage: parser session이 같은 트리의 실제 소유권 이전을 검사.
// Related: crates/kodstar-core/src/infrastructure/parse/session.rs.

use super::*;

#[test]
fn a_single_ast_is_transferred_to_the_second_walk_and_cleared_between_files() -> Result<()> {
    let grammar = tree_sitter_rust::LANGUAGE.into();
    let cancel = Cancellation::default();
    let mut parser = ParseSession::new(65536);
    parser.begin_file(true);
    let first = parser.parse_tree(&grammar, Path::new("a.rs"), b"fn first() {}", &cancel)?;
    parser.replay();
    let second = parser.parse_tree(&grammar, Path::new("a.rs"), b"fn first() {}", &cancel)?;
    // Tree::clone copies its root wrapper; immutable child subtrees retain their allocation.
    let first_id = first.root_node().named_child(0).expect("function").id();
    assert_eq!(
        first_id,
        second.root_node().named_child(0).expect("function").id()
    );
    assert!(parser.tree.is_none());
    parser.end_file();
    parser.begin_file(true);
    let next = parser.parse_tree(&grammar, Path::new("b.rs"), b"fn first() {}", &cancel)?;
    assert_ne!(
        first_id,
        next.root_node().named_child(0).expect("function").id()
    );
    parser.end_file();
    assert!(parser.tree.is_none());
    Ok(())
}

#[test]
fn multiple_asts_drop_retention_and_replay_still_checks_cancellation() -> Result<()> {
    let grammar = tree_sitter_rust::LANGUAGE.into();
    let cancel = Cancellation::default();
    let mut parser = ParseSession::new(65536);
    parser.begin_file(true);
    parser.parse_tree(&grammar, Path::new("a.rs"), b"fn first() {}", &cancel)?;
    assert!(parser.tree.is_some());
    parser.parse_tree(&grammar, Path::new("a.rs"), b"fn second() {}", &cancel)?;
    assert!(parser.tree.is_none());
    parser.begin_file(true);
    parser.parse_tree(&grammar, Path::new("a.rs"), b"fn first() {}", &cancel)?;
    parser.replay();
    cancel.cancel();
    assert!(
        parser
            .parse_tree(&grammar, Path::new("a.rs"), b"fn first() {}", &cancel)
            .is_err()
    );
    parser.end_file();
    assert!(parser.tree.is_none());
    Ok(())
}

#[test]
fn native_grammars_read_macro_sites_without_a_repair_pass() -> Result<()> {
    let source = r#"#ifdef __cplusplus
extern "C" {
#endif
#define EACH(X) X(BLUE)
enum Color {
#define ADD(c) COLOR_##c,
  EACH(ADD)
#undef ADD
  LAST DEPRECATED(1.2.3, "old")
};
struct List { LIST_HEAD(entries, Entry) items; };
API_PUBLIC int target(int x) CHECK_FMT(1,2);
EXPORT(void execute(void)) {
  compare(fetch(), !=, right());
  take(ptr, struct Entry, field);
  emit(1,, unsigned int);
}
#ifdef __cplusplus
}
#endif
"#;
    for lang in [Language::C, Language::Cpp] {
        let path = Path::new(if lang == Language::C {
            "item.c"
        } else {
            "item.cpp"
        });
        let grammar = crate::infrastructure::languages::grammar(lang, path)?;
        let mut session = ParseSession::new(65536);
        let tree =
            session.parse_candidate(&grammar, path, source.as_bytes(), &Cancellation::default())?;
        let root = tree.root_node();
        assert!(!root.has_error(), "{lang:?}: {}", root.to_sexp());
        for (text, expected) in [
            ("!=", "macro_operator"),
            ("struct Entry", "macro_tag_argument"),
            ("EACH(ADD)", "macro_enumerator"),
            ("DEPRECATED(1.2.3, \"old\")", "macro_attribute"),
            ("LIST_HEAD(entries, Entry)", "macro_field_type"),
            ("CHECK_FMT(1,2)", "macro_suffix"),
            ("fetch()", "call_expression"),
            ("right()", "call_expression"),
        ] {
            let start = source.find(text).expect("source site");
            let end = start + text.len();
            let node = root
                .named_descendant_for_byte_range(start, end)
                .expect("argument");
            assert_eq!(
                (node.kind(), node.byte_range()),
                (expected, start..end),
                "{lang:?} {text}"
            );
        }
    }
    Ok(())
}

#[test]
fn cpp_macro_contexts_leave_expressions_and_raw_strings_intact() -> Result<()> {
    let source = r##"inline BOX_OF(Item) *read(int x) {return nullptr;}
void write(BOX_OF(Item) *items) {
  auto *ptr = static_cast<BOX_OF(Item) *>(opaque);
  call(SIZE_OF(items) * count);
  auto label = R"doc(SOME_MACRO(a,,b) /* */)doc";
  client.start()
#if ENABLE_EXTRA
    .with_arg(nested())
#endif
    .done();
  EXPECT_FAILURE(Client c("https://example.test"));
  CHECK(convert() == R"("ab"cd")"s);
}
TEST_CASE(R"abcdefghijklmnop(t"(")abcdefghijklmnop") { next(); }
"##;
    let path = Path::new("types.cpp");
    let grammar = crate::infrastructure::languages::grammar(Language::Cpp, path)?;
    let mut session = ParseSession::new(65536);
    let tree =
        session.parse_candidate(&grammar, path, source.as_bytes(), &Cancellation::default())?;
    let root = tree.root_node();
    assert!(!root.has_error(), "{}", root.to_sexp());
    for (input, expected) in [
        ("SIZE_OF(items)", "call_expression"),
        ("SIZE_OF(items) * count", "binary_expression"),
        ("SOME_MACRO(a,,b)", "raw_string_content"),
        ("nested()", "call_expression"),
        ("convert()", "call_expression"),
        ("next()", "call_expression"),
        ("Client c(\"https://example.test\")", "macro_direct_init"),
    ] {
        let start = source.find(input).expect("test input");
        let node = root
            .named_descendant_for_byte_range(start, start + input.len())
            .expect("node");
        assert_eq!(node.kind(), expected, "{input}");
    }
    Ok(())
}

#[test]
fn native_platform_declarations_and_operators_keep_argument_boundaries() -> Result<()> {
    let c = r#"static char *name(input)
char *input;
{ return input; }
#define LOG(fmt,args...) emit(fmt, args)
int f(const char *, ...) CHECK_FORMAT(1,2) NO_RETURN;
static void WINAPI (*dispatch)(int) = 0;
static HT_HEAD(index, entry) map = { 0 };
int enabled[] = {
#define ROW(x) x
  ROW(1),
#undef ROW
};
void run(void) {
  __declspec(align(8)) char buf[16];
  register int id __asm__("r0") = 1;
  FETCH(const char *, buf) = data;
  take(struct Record *);
  tt_assert(check(id))
  return;
}
"#;
    let cpp = r#"template<class T, void (T::*)(int) const = &T::call> struct HasCall {};
template<typename T> struct Predicate : decltype(make<T>()) {};
template<typename T> std::enable_if_t<sizeof(T) >= sizeof(int), T> make(T x) {return x;}
void examine(struct Record *input) {
    char **items = new char *[16];
    check(0xaa'bb'cc'dd);
    send((first ^ second), call(input));
}
"#;
    for (kind, path, source) in [
        (Language::C, "platform.c", c),
        (Language::Cpp, "platform.cpp", cpp),
    ] {
        let path = Path::new(path);
        let grammar = crate::infrastructure::languages::grammar(kind, path)?;
        let mut session = ParseSession::new(65536);
        let tree =
            session.parse_candidate(&grammar, path, source.as_bytes(), &Cancellation::default())?;
        let root = tree.root_node();
        assert!(!root.has_error(), "{kind:?} {}", root.to_sexp());
        let expression = if kind == Language::C {
            "check(id)"
        } else {
            "call(input)"
        };
        let start = source.find(expression).expect("nested call");
        let node = root
            .named_descendant_for_byte_range(start, start + expression.len())
            .expect("site");
        assert_eq!(node.kind(), "call_expression");
        assert_eq!(node.byte_range(), start..start + expression.len());
    }
    Ok(())
}
