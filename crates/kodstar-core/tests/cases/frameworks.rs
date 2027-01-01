// Purpose: Verify that framework handlers and contract declarations share one dispatch graph.
// Pattern: Cross-language integration tests.
// Usage: The engine suite resolves real literal URLs through the project's public queries.
// Related: crates/kodstar-core/src/application/analysis/resolve/semantic.rs, crates/kodstar-core/src/infrastructure/parse/framework/routes.rs.

use crate::support::*;
use kodstar_core::*;

#[test]
fn concrete_clients_reach_declared_endpoints_across_all_source_languages() -> TestResult {
    let p = Project::new()?;
    let handlers = [
        (
            "py",
            "fast.py",
            "pyread",
            r##"from fastapi import FastAPI
app = FastAPI()
@app.get("/py/{id}")
def pyread(id):return id"##,
        ),
        (
            "fl",
            "flask.py",
            "flread",
            r##"from flask import Flask
app=Flask(__name__)
@app.route('/fl/<int:id>')
def flread(id):return id"##,
        ),
        (
            "dj",
            "django.py",
            "detail",
            r##"from django.urls import path
def detail(request,id):return id
urlpatterns=[path("dj/<int:id>",detail)]"##,
        ),
        (
            "js",
            "web.js",
            "jsread",
            r##"import express from "express"; const app=express(); function jsread(req,res){return res;} app.get('/js/:id',jsread);"##,
        ),
        (
            "ts",
            "hono.ts",
            "tsread",
            r##"import {Hono} from 'hono';const app=new Hono(); function tsread(c){return c;} app.get('/ts/:id',tsread);"##,
        ),
        (
            "ax",
            "axum.rs",
            "axread",
            r##"use axum::{Router,routing::get}; async fn axread(){} fn app(){Router::new().route("/ax/{id}",get(axread));}"##,
        ),
        (
            "actix",
            "actix.rs",
            "actread",
            r##"use actix_web::get; #[get("/actix/{id}")] async fn actread(){}"##,
        ),
        (
            "go",
            "api.go",
            "readGo",
            r##"package app
import "net/http"
func readGo(w http.ResponseWriter,r *http.Request){}
func Register(){http.HandleFunc("GET /go/{id}", readGo)}
"##,
        ),
        (
            "spring",
            "Spring.java",
            "Items::read",
            r##"import org.springframework.web.bind.annotation.*;
@RestController @RequestMapping("/spring") class Items { @GetMapping("/{id}") public int read(int id){return id;} }"##,
        ),
        (
            "kt",
            "K.kt",
            "Items::show",
            r##"import org.springframework.web.bind.annotation.*
@RestController
@RequestMapping("/kt")
class Items {
 @GetMapping("/{id}")
 fun show(id: Int): Int = id
}
"##,
        ),
        (
            "cs",
            "A.cs",
            "Orders::Pick",
            r##"using Microsoft.AspNetCore.Builder;
class Orders{static int Pick(int x){return x;} void Setup(WebApplication app){app.MapGet("/cs/{id}",Pick);}}"##,
        ),
        (
            "ph",
            "web.php",
            "Items::show",
            r##"<?php
use Illuminate\Support\Facades\Route;
class Items {public function show($id){return $id;}}
Route::get('/ph/{id}',[Items::class,'show']);"##,
        ),
        (
            "sw",
            "web.swift",
            "swiftread",
            r##"import Vapor
func swiftread(_ req: Request) -> String { return "a" }
func routes(_ app: Application){ app.get("sw", ":id", use: swiftread) }
"##,
        ),
        (
            "rb",
            "app.rb",
            "app.rb",
            r##"require 'sinatra'
get '/rb/:id' do
  "ok"
end
"##,
        ),
        (
            "sc",
            "C.scala",
            "Api::read",
            r##"import cask._
object Api extends cask.MainRoutes {
  @cask.get("/sc/:id")
  def read(id: String): String = id
}"##,
        ),
        (
            "zig",
            "server.zig",
            "show",
            r##"const httpz = @import("httpz");
fn show() void {}
fn routes(router: anytype) void { router.get("/zig/:id", show, .{}); }
"##,
        ),
        (
            "c",
            "server.c",
            "c_read",
            r##"#include <event2/http.h>
static void c_read(void *req, void *data) {}
void api(void *server){ evhttp_set_cb(server, "/c/7", c_read, 0); }
"##,
        ),
        (
            "cpp",
            "server.cpp",
            "cpp_read",
            r##"#include "httplib.h"
void cpp_read() {}
void routes(){ httplib::Server server; server.Get("/cpp/7", cpp_read); }
"##,
        ),
        (
            "ex",
            "app.ex",
            "MyController::show",
            r##"defmodule Router do
 use Phoenix.Router
 get "/ex/:id", MyController, :show
end
defmodule MyController do
 def show(conn, params), do: conn
end
"##,
        ),
        (
            "erl",
            "api.erl",
            "init/2",
            r##"-module(api).
-export([routes/0, init/2]).
routes() -> cowboy_router:compile([{'_', [{"/erl/:id", api, []}]}]).
init(Req, State) -> {ok,Req,State}.
"##,
        ),
        (
            "lisp",
            "main.lisp",
            "handler",
            r##"(defun handler () t)
(hunchentoot:create-prefix-dispatcher "/lisp/7" #'handler)
"##,
        ),
        (
            "next",
            "app/next/[id]/route.ts",
            "GET",
            r##"export async function GET(){return 0;}"##,
        ),
        (
            "astro",
            "src/pages/astro/[id].astro",
            "src/pages/astro/[id].astro",
            r##"---
const message = "ok";
---
<div>{message}</div>"##,
        ),
        (
            "sk",
            "src/routes/sk/[id]/+server.ts",
            "GET",
            r##"export function GET(){return 'ok'}"##,
        ),
        (
            "nest",
            "nest.ts",
            "Orders::list",
            r##"@Controller('nest') export class Orders { @Get(':id') list(){return 1;} }"##,
        ),
    ];
    let mut client = String::new();
    for (i, (route, file, _, source)) in handlers.iter().enumerate() {
        p.write(file, &format!("{source}\n"))?;
        client.push_str(&format!(
            "export function request{i}(){{return fetch('/{route}/7');}}\n"
        ));
    }
    p.write("client.ts", &client)?;
    let report = p.build(false)?;
    assert_eq!(report.coverage.analyzed_files, handlers.len() as u64 + 1);
    for (i, (_, file, target, _)) in handlers.iter().enumerate() {
        let rows = p.query(Query::Deps {
            selector: selector("client.ts", &format!("request{i}")),
        })?;
        let deps = relationships(&rows)
            .into_iter()
            .filter(|edge| edge.relation == "depends_on")
            .filter_map(|edge| edge.target.as_ref())
            .map(|t| (t.file.as_str(), t.qualified_name.as_str()))
            .collect::<Vec<_>>();
        assert_eq!(deps, [(*file, *target)], "{file}");
    }
    p.doctor()?;
    Ok(())
}

#[test]
fn api_contract_and_implementation_are_separate_hops_and_retract_on_change() -> TestResult {
    let p = Project::new()?;
    p.write(
        "view.ts",
        "export function save(){return fetch('/orders/18?detail=1',{method:'POST'})}",
    )?;
    p.write(
        "openapi.yaml",
        "openapi: 3.0.0\npaths:\n  /orders/{id}:\n    post:\n      operationId: updateOrder\n",
    )?;
    let code = "from fastapi import FastAPI\napp=FastAPI()\n@app.post('/orders/{number}')\ndef update(number): return number\n";
    p.write("orders.py", code)?;
    let query = Query::Deps {
        selector: selector("openapi.yaml", "updateOrder"),
    };
    p.build(false)?;
    let caller = p.query(Query::Deps {
        selector: selector("view.ts", "save"),
    })?;
    assert!(
        relationships(&caller)
            .iter()
            .any(|r| r.target.as_ref().is_some_and(|t| t.name == "updateOrder"))
    );
    for (source, linked) in [
        (code.to_string(), true),
        (code.replace("post", "get"), false),
        (code.to_string(), true),
    ] {
        p.write("orders.py", &source)?;
        p.build(false)?;
        assert_eq!(
            relationships(&p.query(query.clone())?)
                .iter()
                .any(|r| r.target.as_ref().is_some_and(|t| t.name == "update")),
            linked
        );
    }
    p.doctor()?;
    Ok(())
}

#[test]
fn parameter_constraints_ambiguity_methods_and_shadowed_routers_are_not_guessed() -> TestResult {
    let p = Project::new()?;
    p.write("views.py","from flask import Flask\napp=Flask(__name__)\n@app.get('/orders/<int:id>')\ndef order(id):return id\n")?;
    p.write(
        "routers.ts",
        r#"import express from 'express';const app=express();
function a(){}function b(){}function shadow(app){app.get('/fake',a)}
app.get('/duplicate/:id',a);app.get('/duplicate/:num',b);"#,
    )?;
    p.write(
        "requests.ts",
        r#"export function check(){
        fetch('/orders/text');fetch('/orders/5',{method:'DELETE'});
        fetch('/fake');fetch('/duplicate/5');fetch('https://outside.example/orders/7');
        fetch('/orders/2',{...options});
    }"#,
    )?;
    p.build(false)?;
    let rows = p.query(Query::Deps {
        selector: selector("requests.ts", "check"),
    })?;
    assert!(
        !relationships(&rows)
            .iter()
            .any(|r| r.relation == "depends_on" && r.target.is_some())
    );
    Ok(())
}

#[test]
fn hono_rpc_and_middleware_context_stay_in_their_app_and_path() -> TestResult {
    let p = Project::new()?;
    p.write(
        "server.ts",
        r#"import {Hono} from 'hono';
const app=new Hono(); const other=new Hono();
function good(c,next){c.set('auth',true);return next();}
function unrelated(c,next){c.set('auth',false);return next();}
function wrongPath(c,next){c.set('auth',true);return next();}
function read(c){return c.json(c.get('auth'));}
other.use('*',unrelated);app.use('/else/*',wrongPath);
app.use('/base/*',good);app.get('/base/hello',read);"#,
    )?;
    p.write("client.ts","import {hc} from 'hono/client'; const client=hc<AppType>('/base'); export function request(){return client.hello.$get();}")?;
    p.build(false)?;
    for (file, name, expected) in [
        ("client.ts", "request", "read"),
        ("server.ts", "read", "good"),
    ] {
        let rows = p.query(Query::Deps {
            selector: selector(file, name),
        })?;
        let actual = relationships(&rows)
            .into_iter()
            .filter(|r| r.relation == "depends_on")
            .filter_map(|r| r.target.as_ref().map(|t| t.name.as_str()))
            .collect::<Vec<_>>();
        assert_eq!(actual, [expected]);
    }
    Ok(())
}

#[test]
fn client_templates_nested_prefixes_and_method_changes_are_reconciled() -> TestResult {
    let p = Project::new()?;
    p.write(
        "api.kt",
        r#"import io.ktor.server.routing.*
fun endpoints(){
    routing {
        route("/ktor") {
            get("/{id}") { call.respond("ok") }
        }
    }
}
"#,
    )?;
    p.write(
        "client.ts",
        r#"export function read(id:string){return fetch(`/ktor/${id}?show=1`);}
export function wrong(host:string){return fetch(`${host}/ktor/3`);}
export function save(){return fetch('/store/3',{method:'POST'});}"#,
    )?;
    let source = "import express from 'express';const app=express();function write(){}app.post('/store/:key',write);";
    p.write("server.ts", source)?;
    p.build(false)?;
    let check = |name: &str| {
        p.query(Query::Deps {
            selector: selector("client.ts", name),
        })
    };
    assert!(
        relationships(&check("read")?)
            .iter()
            .any(|e| e.target.as_ref().is_some_and(|t| t.name == "endpoints"))
    );
    assert!(
        !relationships(&check("wrong")?)
            .iter()
            .any(|e| e.relation == "depends_on")
    );
    for (verb, present) in [("post", true), ("get", false), ("post", true)] {
        p.write(
            "server.ts",
            &source.replace("app.post", &format!("app.{verb}")),
        )?;
        p.build(false)?;
        assert_eq!(
            relationships(&check("save")?)
                .iter()
                .any(|e| e.target.as_ref().is_some_and(|t| t.name == "write")),
            present
        );
    }
    Ok(())
}

#[test]
fn validation_schema_and_default_form_action_are_visible_to_callers() -> TestResult {
    let p = Project::new()?;
    p.write(
        "api.ts",
        r#"import {Hono} from 'hono';
import {zValidator} from '@hono/zod-validator';
import {z} from 'zod';
const app=new Hono();
const input=z.object({q:z.string()});
function handle(c){return c.json(c.req.valid("json"));}
app.post('/checkout',zValidator('json',input),handle);"#,
    )?;
    p.write(
        "src/routes/checkout/+page.server.ts",
        "export const actions={default: async ()=>submit()};",
    )?;
    p.write(
        "src/routes/order/+page.server.ts",
        "export const actions={default: async ()=>submit()};",
    )?;
    p.write("submit.ts","export function send(){return fetch('/order',{method:'POST'});} export function ambiguous(){return fetch('/checkout',{method:'POST'});}")?;
    p.build(false)?;
    let handler = p.query(Query::Deps {
        selector: selector("api.ts", "handle"),
    })?;
    assert!(
        relationships(&handler)
            .iter()
            .any(|r| r.rule == "route_validation_schema"
                && r.target.as_ref().is_some_and(|t| t.name == "input"))
    );
    let action = p.query(Query::Deps {
        selector: selector("submit.ts", "send"),
    })?;
    assert!(relationships(&action).iter().any(|r| {
        r.target
            .as_ref()
            .is_some_and(|t| t.file == "src/routes/order/+page.server.ts")
    }));
    let ambiguous = p.query(Query::Deps {
        selector: selector("submit.ts", "ambiguous"),
    })?;
    assert!(
        !relationships(&ambiguous)
            .iter()
            .any(|r| r.relation == "depends_on" && r.target.is_some())
    );
    p.doctor()?;
    Ok(())
}
