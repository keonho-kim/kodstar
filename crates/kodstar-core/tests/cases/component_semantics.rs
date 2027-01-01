// Purpose: Exercise callback ownership, template signals, hydration and design-token dependencies.
// Pattern: Integration test.
// Usage: The engine test suite checks observable project relationships after edits.
// Related: crates/kodstar-core/src/infrastructure/parse/framework/ui.rs, crates/kodstar-core/src/infrastructure/formats/contracts/css.rs.

use crate::support::*;
use kodstar_core::*;

#[test]
fn react_event_props_reach_the_supplied_callback_and_its_state() -> TestResult {
    let p = Project::new()?;
    p.write(
        "Props.tsx",
        r##"import {useState} from 'react';
import {Child} from './Child';
export function Parent(){
 const [count,setCount]=useState(0);
 function increment(){setCount(count+1);}
 return <Child onSave={increment} />
}"##,
    )?;
    p.write(
        "Child.tsx",
        r##"export function Child({onSave}){return <button onClick={onSave}>Go</button>}"##,
    )?;

    p.build(false)?;
    for (file, name, dest) in [
        ("Child.tsx", "Child", "Parent::increment"),
        ("Props.tsx", "Parent::increment", "Parent::setCount"),
        ("Props.tsx", "Parent::setCount", "Parent::count"),
    ] {
        let rows = p.query(Query::Deps {
            selector: selector(file, name),
        })?;
        assert!(
            relationships(&rows)
                .iter()
                .any(|r| r.target.as_ref().is_some_and(|t| t.qualified_name == dest)),
            "{name} {:?}",
            rows.rows
        );
    }
    p.write(
        "Child.tsx",
        "export function Child({onSave}){return <button>disabled</button>}",
    )?;
    for full in [false, true] {
        p.build(full)?;
        let rows = p.query(Query::Deps {
            selector: selector("Child.tsx", "Child"),
        })?;
        assert!(
            !relationships(&rows)
                .iter()
                .any(|r| r.rule == "component_callback")
        );
    }
    p.doctor()?;
    Ok(())
}

#[test]
fn file_conventions_link_layouts_loaders_and_component_execution_boundaries() -> TestResult {
    let p = Project::new()?;
    p.write("Counter.tsx",r##"import {useState, useMemo, useEffect} from 'react';
import { Button } from '@astryxdesign/core';
import { checkout } from './server';
export function Counter() {
 const [count, setCount]=useState(0);
 const doubled=useMemo(()=>count*2,[count]);
 useEffect(()=>console.log(doubled), [doubled]);
 function increase(){setCount(count+1);}
 return <form action={checkout}><Button onClick={increase} style={{color:"var(--brand)"}}>{doubled}</Button></form>;
}"##)?;
    p.write(
        "server.ts",
        r##""use server";
export async function checkout(){return 1;}"##,
    )?;
    p.write(
        "app/layout.tsx",
        r##"export default function Layout({children}){return children;}"##,
    )?;
    p.write("app/shop/[id]/page.tsx",r##"import { Counter } from '../../../Counter'; export default function Shop(){return <Counter/>}"##)?;
    p.write(
        "style.css",
        r##":root { --base: #f00; --brand:var(--base); }"##,
    )?;
    p.write(
        "client.ts",
        r##"export function getShop(){return fetch('/shop/12');}
export function getItem(){return fetch('/items/toy');}
export function getDocs(){return fetch('/docs/demo');}"##,
    )?;
    p.write("src/routes/items/[id]/+page.svelte",r##"<script lang="ts">let n = $state(0); const doubled=$derived(n*2); function increment(){n++;}</script>
<button onclick={increment}>{doubled}</button>"##)?;
    p.write(
        "src/routes/items/[id]/+page.server.ts",
        r##"export function load(){return {price:42};}"##,
    )?;
    p.write("src/routes/+layout.svelte", r##"<slot/>"##)?;
    p.write(
        "src/pages/docs/[name].astro",
        r##"---
import {Counter} from '../../../Counter'
---
<Counter client:load/>"##,
    )?;
    p.write("Widget.vue",r##"<script setup>import {ref,computed,onMounted} from 'vue';
const count=ref(0);const label=computed(()=>count.value);function start(){} onMounted(start)</script>
<template><button @click="start">{{label}}</button></template>"##)?;

    p.build(false)?;
    let kit = "src/routes/items/[id]/+page.svelte";
    let astro = "src/pages/docs/[name].astro";
    for (file, name, dest, rule) in [
        ("client.ts", "getShop", "Shop", "literal_http_route"),
        ("client.ts", "getItem", kit, "literal_http_route"),
        ("client.ts", "getDocs", astro, "literal_http_route"),
        (
            "app/shop/[id]/page.tsx",
            "Shop",
            "Layout",
            "contract_identity",
        ),
        (kit, kit, "load", "contract_identity"),
        (kit, kit, "src/routes/+layout.svelte", "contract_identity"),
        (kit, kit, "doubled", "template_state_read"),
        (kit, "doubled", "n", "local_data_dependency"),
        ("Widget.vue", "Widget.vue", "label", "template_state_read"),
        (astro, astro, "Counter", "hydrated_component"),
        ("Counter.tsx", "Counter", "checkout", "server_action"),
        (
            "Counter.tsx",
            "Counter",
            "token:--brand",
            "contract_identity",
        ),
        ("style.css", "--brand", "token:--base", "contract_identity"),
    ] {
        let rows = p.query(Query::Deps {
            selector: selector(file, name),
        })?;
        assert!(
            relationships(&rows)
                .iter()
                .any(|r| r.rule == rule
                    && r.target.as_ref().is_some_and(|t| t.qualified_name == dest)),
            "{name} {dest} {:?}",
            rows.rows
        );
    }
    let flow = p.query(Query::Flow {
        selector: selector("style.css", "--brand"),
    })?;
    assert!(
        matches!(flow.rows.first(),Some(QueryRow::Flow{kind:"contract",inputs,..}) if inputs==&["--base"])
    );
    p.doctor()?;
    Ok(())
}

#[test]
fn token_aliases_ignore_comments_and_strings_and_follow_redefinitions() -> TestResult {
    let p = Project::new()?;
    let css = r#":root { /* --fake:var(--bad); */ --base: red; --alt: blue; --selected:var(--base); }
.item::before {content:'--str:var(--bad)';}"#;
    for name in ["--base", "--alt"] {
        p.write(
            "theme.css",
            &css.replace("var(--base)", &format!("var({name})")),
        )?;
        p.build(false)?;
        let rows = p.query(Query::Flow {
            selector: selector("theme.css", "--selected"),
        })?;
        assert!(matches!(rows.rows.first(),Some(QueryRow::Flow{inputs,..}) if inputs==&[name]));
        let defs = p.query(Query::Symbols {
            file: "theme.css".into(),
        })?;
        assert!(!defs.rows.iter().any(
            |r| matches!(r,QueryRow::Symbol(s) if matches!(s.name.as_str(),"--fake"|"--str"))
        ));
    }
    Ok(())
}

#[test]
fn indexed_design_components_and_context_imports_resolve_through_package_exports() -> TestResult {
    let p = Project::new()?;
    p.write(
        "package.json",
        r#"{"private":true,"workspaces":["packages/*"]}"#,
    )?;
    p.write(
        "packages/design/package.json",
        r#"{"name":"@astryxdesign/core","exports":"./src/index.tsx"}"#,
    )?;
    p.write(
        "packages/design/src/index.tsx",
        "export function Button(){return <button/>}",
    )?;
    p.write(
        "theme.ts",
        "import {createContext} from 'react'; export const Theme=createContext('base');",
    )?;
    p.write(
        "Panel.tsx",
        r#"import {Theme} from './theme';
import {useContext} from 'react';
import {Button as Save} from '@astryxdesign/core';
export function Panel(){const theme=useContext(Theme);return <Save theme={theme}/>;}"#,
    )?;
    p.build(false)?;
    let deps = p.query(Query::Deps {
        selector: selector("Panel.tsx", "Panel"),
    })?;
    for (name, file) in [
        ("Button", "packages/design/src/index.tsx"),
        ("Theme", "theme.ts"),
    ] {
        assert!(relationships(&deps).iter().any(|r| {
            r.target
                .as_ref()
                .is_some_and(|t| t.name == name && t.file == file)
        }));
    }
    let flow = p.query(Query::Flow {
        selector: selector("Panel.tsx", "Panel::theme"),
    })?;
    assert!(
        matches!(flow.rows.first(),Some(QueryRow::Flow{kind:"state",inputs,..}) if inputs==&["Theme"])
    );
    Ok(())
}

#[test]
fn shadowed_names_and_commented_markup_do_not_create_signal_reads() -> TestResult {
    let p = Project::new()?;
    p.write(
        "view.svelte",
        r#"<script>
    let value=$state(0);
    function shadow(){const value=4;return value;}
    function another(value){return value;}
    </script><!-- {value} --><style>.x{content:"{value}"}</style>"#,
    )?;
    p.build(false)?;
    for name in ["view.svelte", "shadow", "another"] {
        let deps = p.query(Query::Deps {
            selector: selector("view.svelte", name),
        })?;
        assert!(
            !relationships(&deps)
                .iter()
                .any(|r| r.target.as_ref().is_some_and(|t| t.name == "value")),
            "{name} {:?}",
            deps.rows
        );
    }
    Ok(())
}

#[test]
fn markup_navigation_selects_registered_page_or_action_by_verb() -> TestResult {
    let p = Project::new()?;
    p.write("src/routes/list/+page.svelte", "<p>List</p>")?;
    p.write(
        "src/routes/list/+page.server.ts",
        "export const actions={default:async()=>null};export function load(){return 1;}",
    )?;
    p.write(
        "src/routes/list/+page.ts",
        "export function load(){return 2;}",
    )?;
    p.write("index.html",r#"<a href="/list">View</a><form action="/list" method="post"></form><a href="https://outside/list">Other</a>"#)?;
    p.build(false)?;
    let rows = p.query(Query::Deps {
        selector: selector("index.html", "index.html"),
    })?;
    let links: Vec<_> = relationships(&rows)
        .into_iter()
        .filter(|r| r.relation == "depends_on")
        .collect();
    assert_eq!(links.len(), 2, "{links:?}");
    assert!(links.iter().any(|r| {
        r.expression == "POST /list"
            && r.target
                .as_ref()
                .is_some_and(|t| t.name == "actions.default")
    }));
    let file = "src/routes/list/+page.svelte";
    let page = p.query(Query::Deps {
        selector: selector(file, file),
    })?;
    assert_eq!(
        relationships(&page)
            .into_iter()
            .filter(|r| r.target.as_ref().is_some_and(|t| t.name == "load"))
            .count(),
        2
    );
    Ok(())
}
