// Purpose: 파일별 스코프 결과를 SQL과 대조하고 예산 초과 시 조회 전환을 검증한다.
// Pattern: Differential Test.
// Usage: 같은 입력에서 원자 ID와 문자열 조인 양쪽의 바인딩 선택을 비교한다.
// Related: crates/kodstar-core/src/application/analysis/resolve/scopes.rs, crates/kodstar-core/src/application/analysis/resolve/prepared.rs.

use super::{Atoms, Binding, Lexical};
use crate::application::analysis::resolve::reuse::Key;
use crate::application::analysis::resolve::{preparation, prepared::Prepared};
use crate::infrastructure::index::{self, cached::Sql};
use rusqlite::params;

#[test]
fn file_and_sql_lookups_agree_on_shadowing_and_language_rules()
-> Result<(), Box<dyn std::error::Error>> {
    let temporary = tempfile::tempdir()?;
    let c = index::open(
        &temporary.path().canonicalize()?.join("index.sqlite"),
        temporary.path(),
        true,
        2 << 20,
    )?;
    index::prepare_write(&c)?;
    c.execute_batch(preparation::STAGING)?;
    c.execute_batch(
        "INSERT INTO files(id,path,language,module,path_module,path_package,package,content_hash,size,status)
         VALUES(1,X'61','ruby','m','m','p','p',zeroblob(32),100,'analyzed');
         INSERT INTO scopes VALUES(1,0,NULL,0,100),(1,29,0,3,97);
         INSERT INTO bindings(file_id,scope_id,name,name_key,module_name,kind,namespace,start_byte,end_byte)
         VALUES(1,0,'package','package','example.com/mod','go_import','any',0,0),
               (1,0,'*','*','one','import','any',2,2),
               (1,29,'*','*','nested','import','any',5,5);
         INSERT INTO symbols(id,file_id,local_id,scope_id,syntax_key,name,name_key,syntax_qualified_name,syntax_kind,language,signature,exported,start_byte,end_byte,line,column_byte,end_line,end_column_byte)
         VALUES(7,1,0,0,zeroblob(32),'m','m','m','file','ruby','',0,0,100,1,1,1,101);"
    )?;
    for (name, kind, start) in [
        ("Ref", "local", 7),
        ("ref", "local", 6),
        ("Ref", "php_method", 8),
        ("x", "local", 1),
        ("x", "owner_hint", 4),
        ("call", "import", 2),
        ("call!", "local", 5),
        ("f", "lisp_local_function", 1),
        ("f", "import", 2),
        ("field", "field", 2),
        ("다국어", "local", 3),
        ("다국어", "function", 3),
        ("globalValue", "python_global", 1),
        ("mod", "elixir_import_exclusion", 5),
        ("out", "export", 5),
        ("out", "commonjs_export_exports", 5),
    ] {
        c.execute(
            "INSERT INTO bindings(file_id,scope_id,name,name_key,kind,namespace,start_byte,end_byte)
             VALUES(1,0,?1,?1,?2,'any',?3,?3)",
            params![name, kind, start],
        )?;
    }
    let prepared = Prepared::new(&c)?;
    let mut snapshot = Lexical::default();
    let sql = Sql::new(&c)?;
    snapshot.load(&sql, 1, 65536, None, false)?;
    let atoms = Atoms::load(&c, 65536, &crate::Cancellation::default())?.ok_or("missing atoms")?;
    let mut raw = Lexical::default();
    raw.load(&sql, 1, 65536, Some(&atoms), false)?;
    for data in [&snapshot, &raw] {
        assert_eq!(data.parent(1, 29), Some(Some(0)));
        assert_eq!(data.stars(0).collect::<Vec<_>>(), [("one", None)]);
        assert_eq!(data.stars(29).collect::<Vec<_>>(), [("nested", None)]);
        assert_eq!(data.go_imports(0).collect::<Vec<_>>(), ["example.com/mod"]);
        assert!(data.python_directive(0, "globalValue"));
        assert!(!data.python_directive(29, "globalValue"));
    }
    for (language, namespace, name) in [
        ("php", "type", "Ref"),
        ("typescript", "value", "다국어"),
        ("go", "any", "package"),
        ("php", "function", "REF"),
        ("php", "value", "REF"),
        ("ruby", "any", "x"),
        ("python", "any", "x"),
        ("rust", "macro", "call!"),
        ("commonlisp", "any", "f"),
        ("go", "any", "field"),
        ("elixir", "any", "mod"),
        ("javascript", "any", "out"),
        ("typescript", "any", "out"),
    ] {
        for position in [3, 6, 10] {
            let ruby_method = language == "ruby";
            let key = Key {
                scope: 0,
                position,
                language,
                namespace,
                ruby_method,
                name,
            };
            let sql = prepared.binding(
                params![
                    1,
                    0,
                    name,
                    position,
                    language,
                    namespace,
                    name.trim_end_matches('!'),
                    ruby_method
                ],
                language != "php" && namespace != "macro",
            )?;
            let winner = |b: Binding| {
                (
                    b.kind,
                    b.position,
                    b.module,
                    b.imported,
                    b.type_name,
                    b.target,
                )
            };
            let expected = sql.map(winner);
            for data in [&snapshot, &raw] {
                let loaded = data.binding(1, &key).expect("snapshot fits");
                assert_eq!(
                    loaded.map(winner),
                    expected,
                    "{language} {name} at {position}"
                );
            }
        }
    }
    // A smaller allowance must not expose an incomplete or stale name table.
    raw.load(&sql, 1, 128, Some(&atoms), false)?;
    assert_eq!(raw.parent(1, 29), Some(Some(0)));
    assert!(raw.for_file(1).is_none());
    assert_eq!(raw.wildcard_scope(1, 29), Some(29));
    raw.load(&sql, 1, 0, None, false)?;
    assert_eq!(raw.parent(1, 29), None);
    Ok(())
}
