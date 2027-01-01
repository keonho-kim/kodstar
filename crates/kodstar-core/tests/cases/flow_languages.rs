// Purpose: Check real argument order and return propagation through every executable frontend.
// Pattern: Cross-language contract test.
// Usage: The engine suite analyzes each fixture in its own isolated root.
// Related: crates/kodstar-core/src/infrastructure/parse/program/frontend.rs, crates/kodstar-core/tests/support/mod.rs.

use crate::support::*;
use kodstar_core::*;

#[test]
fn declaration_and_argument_slots_agree_in_every_frontend() -> TestResult {
    let cases = [
        (
            Language::Python,
            "sample.py",
            "f",
            "def take(a,b):\n    return b\n\ndef f(x,y):\n    return take(x,y)\n",
            "y",
        ),
        (
            Language::JavaScript,
            "sample.js",
            "f",
            "function take(a,b) { return b; } function f(x,y) { return take(x,y); }",
            "y",
        ),
        (
            Language::TypeScript,
            "sample.ts",
            "f",
            "function take(a:number,b:number):number { return b; } function f(x:number,y:number):number { return take(x,y); }",
            "y",
        ),
        (
            Language::Rust,
            "sample.rs",
            "f",
            "fn take(a:i32,b:i32)->i32{b}\nfn f(x:i32,y:i32)->i32{take(x,y)}",
            "y",
        ),
        (
            Language::Go,
            "sample.go",
            "f",
            "package app\nfunc take(a, b int) int { return b }\nfunc f(x, y int) int { return take(x,y) }\n",
            "y",
        ),
        (
            Language::Java,
            "sample.java",
            "Sample::f",
            "class Sample { static int take(int a,int b){return b;} static int f(int x,int y){return take(x,y);} }",
            "y",
        ),
        (
            Language::C,
            "sample.c",
            "f",
            "int take(int a,int b) {return b;}\nint f(int x,int y){return take(x,y);}\n",
            "y",
        ),
        (
            Language::Cpp,
            "sample.cpp",
            "f",
            "int take(int a,int b) {return b;}\nint f(int x,int y){return take(x,y);}\n",
            "y",
        ),
        (
            Language::CSharp,
            "sample.cs",
            "Sample::f",
            "class Sample { static int take(int a,int b){return b;} static int f(int x,int y){return take(x,y);} }",
            "y",
        ),
        (
            Language::Php,
            "sample.php",
            "f",
            "<?php function take($a,$b) {return $b;} function f($x,$y){return take($x,$y);}",
            "$y",
        ),
        (
            Language::Kotlin,
            "sample.kt",
            "f",
            "fun take(a:Int,b:Int):Int = b\nfun f(x:Int,y:Int):Int { return take(x,y) }\n",
            "y",
        ),
        (
            Language::Swift,
            "sample.swift",
            "f",
            "func take(_ a: Int, _ b: Int) -> Int { return b }\nfunc f(_ x: Int, _ y: Int) -> Int { return take(x,y) }\n",
            "y",
        ),
        (
            Language::Ruby,
            "sample.rb",
            "f",
            "def take(a,b)\n  b\nend\ndef f(x,y)\n  take(x,y)\nend\n",
            "y",
        ),
        (
            Language::Scala,
            "sample.scala",
            "Sample::f",
            "object Sample { def take(a:Int, b:Int):Int = b\n def f(x:Int,y:Int):Int = take(x,y) }\n",
            "y",
        ),
        (
            Language::Zig,
            "sample.zig",
            "f",
            "fn take(a:i32,b:i32) i32 { return b; }\nfn f(x:i32,y:i32) i32 { return take(x,y); }\n",
            "y",
        ),
        (
            Language::Elixir,
            "sample.ex",
            "Sample::f",
            "defmodule Sample do\n def take(a,b), do: b\n def f(x,y) do\n   take(x,y)\n end\nend\n",
            "y",
        ),
        (
            Language::Erlang,
            "sample.erl",
            "f/2",
            "-module(sample).\n-export([take/2,f/2]).\ntake(A,B) -> B.\nf(X,Y) -> take(X,Y).\n",
            "Y",
        ),
        (
            Language::CommonLisp,
            "sample.lisp",
            "f",
            "(defun take (a b) b)\n(defun f (x y) (take x y))\n",
            "y",
        ),
        (
            Language::Html,
            "sample.html",
            "f",
            "<script>function take(a,b){return b;} function f(x,y){return take(x,y);}</script>",
            "y",
        ),
        (
            Language::Vue,
            "sample.vue",
            "f",
            "<script>function take(a,b){return b;} function f(x,y){return take(x,y);}</script>",
            "y",
        ),
        (
            Language::Svelte,
            "sample.svelte",
            "f",
            "<script>function take(a,b){return b;} function f(x,y){return take(x,y);}</script>",
            "y",
        ),
        (
            Language::Astro,
            "sample.astro",
            "f",
            "---\nfunction take(a:number,b:number){return b;} function f(x:number,y:number){return take(x,y);}\n---\n",
            "y",
        ),
        (
            Language::Ejs,
            "sample.ejs",
            "f",
            "<% function take(a,b){return b;} function f(x,y){return take(x,y);} %>",
            "y",
        ),
        (
            Language::Blade,
            "sample.blade.php",
            "f",
            "@php function take($a,$b){return $b;} function f($x,$y){return take($x,$y);} @endphp",
            "$y",
        ),
        (
            Language::Razor,
            "sample.razor",
            "f",
            "@code { int take(int a,int b){return b;} int f(int x,int y){return take(x,y);} }",
            "y",
        ),
    ];
    for lang in Language::ALL.into_iter().filter(|l| !l.is_contract()) {
        let &(_, file, name, source, expected) = cases
            .iter()
            .find(|c| c.0 == lang)
            .ok_or_else(|| format!("no call test for {lang}"))?;
        let p = Project::new()?;
        p.write(file, source)?;
        p.build(false)?;
        let result = p.query(Query::Flow {
            selector: selector(file, name),
        })?;
        assert!(
            result.summary.as_ref().is_some_and(|s| s.complete),
            "{file} {:?}",
            result.summary
        );
        assert!(
            matches!(result.rows.first(),Some(QueryRow::Flow{kind:"return",inputs,..}) if inputs==&[expected]),
            "{file} {:?}",
            result.rows
        );
        // Every argument flows into a nested call at a different site.
        // The first actual is intentionally discarded by the outer return.
        let (call, nested, selected) = match lang {
            Language::CommonLisp => ("(take x y)", "(take (take x y) (take y x))", "x"),
            Language::Erlang => ("take(X,Y)", "take(take(X,Y),take(Y,X))", "X"),
            Language::Php | Language::Blade => {
                ("take($x,$y)", "take(take($x,$y),take($y,$x))", "$x")
            }
            _ => ("take(x,y)", "take(take(x,y),take(y,x))", "x"),
        };
        p.write(file, &source.replace(call, nested))?;
        p.build(false)?;
        let result = p.query(Query::Flow {
            selector: selector(file, name),
        })?;
        assert!(
            matches!(result.rows.first(),Some(QueryRow::Flow{kind:"return",inputs,..}) if inputs==&[selected]),
            "{file} {:?}",
            result.rows
        );
        assert!(result.summary.is_some_and(|s| s.complete), "{file}");
    }
    Ok(())
}

#[test]
fn contracts_surface_declared_inputs_instead_of_inventing_executable_returns() -> TestResult {
    let p = Project::new()?;
    p.write(
        "store.sql",
        "CREATE TABLE source_data (n INT); CREATE VIEW view_data AS SELECT n FROM source_data;",
    )?;
    p.write(
        "rpc.proto",
        "syntax = \"proto3\"; message Req {} service Search { rpc Read(Req) returns (Req); }",
    )?;
    p.write(
        "query.graphql",
        "type Query { orders: String } query Fetch { orders }",
    )?;
    p.write(
        "openapi.json",
        r#"{"openapi":"3.0.0","paths":{"/orders":{"get":{"operationId":"listOrders"}}}}"#,
    )?;
    p.write(
        "handler.ts",
        "@Controller('orders') export class Orders { @Get() list() { return 1; } }",
    )?;
    p.build(false)?;
    for (file, name, dependency) in [
        ("store.sql", "view_data", "source_data"),
        ("rpc.proto", "Read", "Req"),
        ("query.graphql", "Fetch", "orders"),
        ("openapi.json", "listOrders", "list"),
    ] {
        let result = p.query(Query::Flow {
            selector: selector(file, name),
        })?;
        assert!(
            matches!(result.rows.first(),Some(QueryRow::Flow{kind:"contract",inputs,..}) if inputs.iter().any(|s|s==dependency)),
            "{file} {:?}",
            result.rows
        );
    }
    Ok(())
}

#[test]
fn rust_module_stack_survives_renames_and_loses_an_invalidated_target() -> TestResult {
    let p = Project::new()?;
    let mut root = String::new();
    for i in 0..45 {
        root.push_str(&format!("mod hop{i};\n"));
        let source = if i == 0 {
            String::from("pub fn f0(x:i32)->i32{x}\n")
        } else {
            format!("pub use crate::hop{}::f{} as f{i};\n", i - 1, i - 1)
        };
        p.write(&format!("hop{i}.rs"), &source)?;
    }
    root.push_str("use crate::hop44::f44;\npub fn run(x:i32)->i32{ f44(x) }\n");
    p.write("lib.rs", &root)?;
    let query = || {
        p.query(Query::Flow {
            selector: selector("lib.rs", "run"),
        })
    };
    p.build(false)?;
    assert!(matches!(query()?.rows.first(),Some(QueryRow::Flow{inputs,..}) if inputs==&["x"]));
    p.write("hop20.rs", "pub use crate::hop21::f21 as f20;\n")?;
    p.build(false)?;
    assert!(query()?.summary.is_some_and(|s| !s.complete));
    p.write("hop20.rs", "pub use crate::hop19::f19 as f20;\n")?;
    p.build(false)?;
    assert!(matches!(query()?.rows.first(),Some(QueryRow::Flow{inputs,..}) if inputs==&["x"]));
    Ok(())
}

#[test]
fn callback_slots_are_bound_per_invocation_and_retracted_with_their_target() -> TestResult {
    let p = Project::new()?;
    let code = "def first(a,b): return a\ndef last(a,b): return b\ndef apply(fn,x,y): return fn(x,y)\ndef run(x,y): return apply(first,x,y)\ndef other(x,y): return apply(last,x,y)\n";
    p.write("higher.py", code)?;
    let check = |name: &str, expected: &str| -> TestResult {
        let rows = p.query(Query::Flow {
            selector: selector("higher.py", name),
        })?;
        assert!(
            matches!(rows.rows.first(),Some(QueryRow::Flow{inputs,..}) if inputs==&[expected]),
            "{name} {:?}",
            rows.rows
        );
        assert!(rows.summary.is_some_and(|s| s.complete));
        Ok(())
    };
    p.build(false)?;
    check("run", "x")?;
    check("other", "y")?;
    p.write(
        "higher.py",
        &code.replace("first(a,b): return a", "first(a,b): return b"),
    )?;
    p.build(false)?;
    check("run", "y")?;
    check("other", "y")?;
    let unbound = p.query(Query::Flow {
        selector: selector("higher.py", "apply"),
    })?;
    assert!(unbound.summary.is_some_and(|s| !s.complete));
    Ok(())
}
