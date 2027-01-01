// Purpose: namespace 조회의 후보 범위와 선언·import 가능 여부를 검증.
// Pattern: Query Regression Test.
// Usage: 실제 엔진 인덱스에 SQLite progress 예산을 적용해 namespace adapter를 검사.
// Related: crates/kodstar-core/src/application/analysis/resolve/namespaces.rs, crates/kodstar-core/src/application/analysis/resolve/namespaces/cxx.rs.

use super::cxx;
use crate::infrastructure::index::{self, cached::Sql};
use crate::{Cancellation, Engine, InitOptions, ProjectOptions};

#[test]
fn php_namespace_declarations_and_importable_owners_have_distinct_visibility()
-> Result<(), Box<dyn std::error::Error>> {
    use crate::application::analysis::resolve::{Lookup, context, preparation, prepared::Prepared};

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
         VALUES(1,X'61','php','a','a','p','p',zeroblob(32),100,'analyzed'),
               (2,X'62','php','b','b','p','p',zeroblob(32),100,'skipped');
         INSERT INTO scopes VALUES(1,0,NULL,0,100),(2,0,NULL,0,100);
         INSERT INTO symbols(file_id,local_id,scope_id,syntax_key,name,name_key,syntax_qualified_name,syntax_kind,language,signature,exported,start_byte,end_byte,line,column_byte,end_line,end_column_byte)
         VALUES(2,1,0,zeroblob(32),'Orders','Orders','App\\Orders','module','php','',0,0,100,1,1,1,101);",
    )?;
    let sql = Sql::new(&c)?;
    let file = context(&sql, 1, None)?.expect("PHP file");
    let prepared = Prepared::new(&c)?;
    let lookup = Lookup::new(&sql, &prepared, &file, None, None, "references", "");
    for (status, expected) in [("skipped", 0), ("analyzed", 1)] {
        c.execute("UPDATE files SET status=?1 WHERE id=2", [status])?;
        super::prepare_paths(&sql)?;
        assert!(lookup.declared_namespace(&file, "App.Orders")?);
        assert!(!lookup.declared_namespace(&file, "App.Missing")?);
        lookup.namespace_files(&file, "App::Orders", 0)?;
        let owners: i64 = c.query_row(
            "SELECT count(*) FROM resolution_module_owners WHERE file_id=2",
            [],
            |row| row.get(0),
        )?;
        assert_eq!(owners, expected);
    }
    Ok(())
}

#[test]
fn cpp_namespace_queries_do_not_scan_unrelated_symbols() -> Result<(), Box<dyn std::error::Error>> {
    let temporary = tempfile::tempdir()?;
    let root = temporary.path().join("project");
    std::fs::create_dir(&root)?;
    let root = root.canonicalize()?;
    let mut source = (0..1000)
        .map(|id| format!("struct Unrelated{id} {{}};\n"))
        .collect::<String>();
    source.push_str("namespace App { namespace Target {} }\n");
    std::fs::write(root.join("main.cpp"), source)?;
    let report = Engine::new(temporary.path().join("cache"))?.init(
        &ProjectOptions::new(root.clone()),
        InitOptions::default(),
        &Cancellation::default(),
        &mut |_| Ok(()),
    )?;
    let mut c = index::open(
        &std::path::Path::new(&report.cache).join("index.sqlite"),
        &root,
        false,
        1024 * 1024,
    )?;
    c.execute_batch(crate::application::analysis::resolve::preparation::STAGING)?;
    let (file, package): (i64, String) =
        c.query_row("SELECT id,package FROM files LIMIT 1", [], |row| {
            Ok((row.get(0)?, row.get(1)?))
        })?;
    let mut calls = 0;
    c.progress_handler(
        100,
        Some(move || {
            calls += 1;
            calls > 20
        }),
    )?;
    let sql = Sql::new(&c)?;
    assert!(cxx::declared(
        &sql,
        file,
        &package,
        "App::Target",
        i64::MAX
    )?);
    assert!(!cxx::declared(
        &sql,
        file,
        &package,
        "App::Missing",
        i64::MAX
    )?);
    assert!(!cxx::declared(
        &sql,
        file,
        "other package",
        "App::Target",
        i64::MAX
    )?);
    assert!(!cxx::declared(&sql, file, &package, "App::Target", 0)?);
    cxx::owners(&sql, file, &package, "App::Target", i64::MAX, 7)?;
    assert_eq!(
        c.query_row(
            "SELECT count(*) FROM resolution_module_owners WHERE depth=7",
            [],
            |row| row.get::<_, u32>(0)
        )?,
        1
    );
    drop(sql);
    c.progress_handler(0, None::<fn() -> bool>)?;
    drop(c);
    temporary.close()?;
    Ok(())
}
