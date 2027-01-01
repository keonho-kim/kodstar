// Purpose: Check projected return values and inferred targets through real source edits.
// Pattern: End-to-end data-flow contracts.
// Usage: The engine suite builds each case in an isolated project.
// Related: crates/kodstar-core/tests/support/mod.rs, crates/kodstar-core/tests/cases/flows.rs.

use crate::support::*;
use kodstar_core::*;

fn expect_inputs(p: &Project, file: &str, name: &str, expected: &[&str]) -> TestResult {
    let result = p.query(Query::Flow {
        selector: selector(file, name),
    })?;
    assert!(
        result.summary.as_ref().is_some_and(|s| s.complete),
        "{name} {:?}",
        result.summary
    );
    assert!(
        matches!(result.rows.first(),Some(QueryRow::Flow{kind:"return",inputs,..}) if inputs==expected),
        "{file} {name} {:?}",
        result.rows
    );
    Ok(())
}

#[test]
fn guards_follow_keyword_order_and_reach_the_right_join_edge() -> TestResult {
    let p = Project::new()?;
    p.write(
        "a.py",
        r#"def pick(mode, x, y):
    if mode == 'yes': return x
    return y
def wrapper(a,b): return pick(y=a,mode='y'+'es',x=b)
def test(v,x,y):
    if v >= 4: return y
    return x
def high(a,b): return test(2*3,a,b)
def low(a,b): return test(4-1,a,b)
def replace(flag,x,y):
    a=x
    if flag: a=y
    return a
def on(x,y): return replace(True,x,y)
def off(x,y): return replace(False,x,y)
"#,
    )?;
    p.build(false)?;
    for (name, expected) in [
        ("wrapper", "b"),
        ("high", "b"),
        ("low", "a"),
        ("on", "y"),
        ("off", "x"),
    ] {
        expect_inputs(&p, "a.py", name, &[expected])?;
    }
    Ok(())
}

#[test]
fn indirect_store_targets_and_nested_returns_survive_wrappers() -> TestResult {
    let p = Project::new()?;
    p.write(
        "test.c",
        r#"typedef struct { int val; } Obj;
void set(Obj *b, int v){ b->val=v; }
int read_cell(Obj *b){ return b->val; }
int combine(int x,int y){ Obj b; b.val=x; set(&b,y); return read_cell(&b); }
void put(int *out,int v){ *out=v; }
void relay(int *out,int v){ put(out,v); }
int change(int a,int b){ int x=a; relay(&x,b); return x; }
int multi(int x,int y){ int *p=&x; int **q=&p; **q=y; return x; }
int index_of(int x,int y){ int a[2]; a[0]=x; a[1]=y;return a[1]; }
"#,
    )?;
    p.build(false)?;
    for (name, expected) in [
        ("combine", "y"),
        ("change", "b"),
        ("multi", "y"),
        ("index_of", "y"),
    ] {
        expect_inputs(&p, "test.c", name, &[expected])?;
    }
    Ok(())
}

#[test]
fn field_paths_preserve_allocation_identity_and_kill_overwritten_subtrees() -> TestResult {
    let p = Project::new()?;
    p.write(
        "a.py",
        r#"class Box: pass
def left(t):return t.left
def identity(t):return t
def make(a,b):
    q=Box()
    q.left=a
    q.right=b
    return q
def wrap(a,b):
    first=Box()
    first.left=a
    second=first
    first=Box()
    first.left=b
    return left(second)
def read(a,b):return left(make(a,b))
def projection(x,y):
    o=Box()
    o.left=x
    o.right=y
    return identity(o).left
def overwrite(obj,x):
    obj.left=x
    return left(obj)
def put(o,x):o.key=x
def relay(o,v):put(o,v)
def effect(a,b):
    o=Box()
    o.key=a
    relay(o,b)
    return o.key
def nested(x,y):
    obj={'p': {'a': x,'b':y}}
    return obj['p']['b']
"#,
    )?;
    p.build(false)?;
    for (name, expected) in [
        ("wrap", "a"),
        ("read", "a"),
        ("projection", "x"),
        ("overwrite", "x"),
        ("effect", "b"),
        ("nested", "y"),
    ] {
        expect_inputs(&p, "a.py", name, &[expected])?;
    }
    Ok(())
}

#[test]
fn invoking_a_reflected_method_requires_a_stable_name_and_builtin() -> TestResult {
    let p = Project::new()?;
    let code = r#"class Service:
    def checkout(self,x,y): return y
def run(s: Service,x,y):
    name="check" + "out"
    return getattr(s,name)(x,y)
def saved(s: Service,x,y):
    callback=getattr(s,'checkout')
    return callback(x,y)
"#;
    p.write("s.py", code)?;
    p.build(false)?;
    for name in ["run", "saved"] {
        expect_inputs(&p, "s.py", name, &["y"])?;
    }
    for changed in [
        code.replace("\"check\" + \"out\"", "input()"),
        format!("{code}\ndef getattr(v,name):return None\n"),
    ] {
        p.write("s.py", &changed)?;
        p.build(false)?;
        let result = p.query(Query::Flow {
            selector: selector("s.py", "run"),
        })?;
        assert!(result.summary.is_some_and(|s| !s.complete));
        assert!(matches!(result.rows.first(),Some(QueryRow::Flow{inputs,..}) if inputs.is_empty()));
    }
    Ok(())
}

#[test]
fn injection_uses_the_registration_scope_and_retracts_changed_providers() -> TestResult {
    let p = Project::new()?;
    p.write(
        "consumer.ts",
        r#"export class Client {
  constructor(@Inject('API') private readonly api: any) {}
  call(x:number,y:number) { return this.api.run(x,y); }
}"#,
    )?;
    p.write("impl.ts","export class First {run(x:number,y:number){return x;}} export class Last {run(x:number,y:number){return y;}}")?;
    let module = r#"import {First,Last} from './impl';
@Module({providers:[{provide:'API',useExisting:'CURRENT'},{provide:'CURRENT',useClass:First}]})
export class Config {}"#;
    for (class, expected) in [("First", "x"), ("Last", "y")] {
        p.write(
            "wiring.ts",
            &module.replace("useClass:First", &format!("useClass:{class}")),
        )?;
        p.build(false)?;
        expect_inputs(&p, "consumer.ts", "Client::call", &[expected])?;
    }
    for mapping in [
        "useExisting:'API'",
        "useClass:First},{provide:'CURRENT',useClass:Last",
    ] {
        p.write("wiring.ts", &module.replace("useClass:First", mapping))?;
        p.build(false)?;
        let result = p.query(Query::Flow {
            selector: selector("consumer.ts", "Client::call"),
        })?;
        assert!(result.summary.is_some_and(|s| !s.complete));
    }
    Ok(())
}

#[test]
fn runtime_member_invocation_excludes_framework_receiver_arguments() -> TestResult {
    let p = Project::new()?;
    p.write("Lib.java",r#"class Lib { static Object take(Object x,Object y){return y;}
static Object test(Object x,Object y) throws Exception { return Lib.class.getMethod("take",Object.class,Object.class).invoke(null,x,y); }}
@Service("fast") class Fast { int run(int x,int y){return y;} }
class Service { @Autowired @Qualifier("fast") Object api;
int use(int x,int y){ return api.run(x,y); } }"#)?;
    p.write("C.cs",r#"class C { public static object Take(object x,object y){return y;}
static object Test(object x,object y){ return typeof(C).GetMethod("Take").Invoke(null,new object[]{x,y}); }}"#)?;
    p.write(
        "client.ts",
        r#"class Impl { serve(x:number,y:number){return x;} }
function r(v:Impl,x:number,y:number){ return Reflect.get(v,'serve')(x,y); }
function computed(v:Impl,x:number,y:number){const k='ser'+'ve';return v[k](x,y);}
function direct(x:number,y:number){const o=new Impl();return o.serve(x,y);}
function get(x:number,y:number){return box(x,y).b;}
function box(x:number,y:number){return {a:x,b:y};}
"#,
    )?;
    p.build(false)?;
    for (file, name, arg) in [
        ("Lib.java", "Lib::test", "y"),
        ("Lib.java", "Service::use", "y"),
        ("C.cs", "C::Test", "y"),
        ("client.ts", "r", "x"),
        ("client.ts", "computed", "x"),
        ("client.ts", "direct", "x"),
        ("client.ts", "get", "y"),
    ] {
        expect_inputs(&p, file, name, &[arg])?;
    }
    Ok(())
}

#[test]
fn distinct_call_continuations_outlive_lexical_alias_and_receiver_chains() -> TestResult {
    let p = Project::new()?;
    let mut code = String::from(
        "class Obj:\n    def take(self,x,y):return y\n    def link(self) -> 'Obj':return self\ndef example(v:Obj,x,y):\n    a0=v\n",
    );
    for i in 1..50 {
        code.push_str(&format!("    a{i}=a{}\n", i - 1));
    }
    code.push_str(&format!(
        "    return a49{}.take(x,y)\n",
        ".link()".repeat(48)
    ));
    p.write("stack.py", &code)?;
    p.build(false)?;
    expect_inputs(&p, "stack.py", "example", &["y"])
}

#[test]
fn constant_exit_changes_invalidate_late_bound_guards_even_without_input_facts() -> TestResult {
    let p = Project::new()?;
    p.write("flags.py", "def value(): return 'yes'\n")?;
    p.write(
        "main.py",
        r#"from flags import value
def mode():return value()
def choose(t,x,y):
    if t == 'yes': return x
    return y
def forwarding(x,y):
    tag=mode()
    return choose(tag,x,y)
def direct(x,y):
    if value() == 'yes': return x
    return y
"#,
    )?;
    for (flag, expected) in [("yes", "x"), ("off", "y"), ("yes", "x")] {
        p.write("flags.py", &format!("def value(): return '{flag}'\n"))?;
        p.build(false)?;
        expect_inputs(&p, "main.py", "forwarding", &[expected])?;
        expect_inputs(&p, "main.py", "direct", &[expected])?;
    }
    Ok(())
}

#[test]
fn native_function_addresses_bind_the_callback_only_at_the_matching_site() -> TestResult {
    let p = Project::new()?;
    let code = r#"int pick(int a,int b){return b;}
int other(int a,int b){return a;}
int apply(int (*f)(int,int),int x,int y){return f(x,y);}
int run(int x,int y){return apply(pick,x,y);}
int separate(int x,int y){return apply(other,x,y);}
int local(int x,int y){int (*f)(int,int)=pick; return f(x,y);}
"#;
    for (body, expected) in [
        (code.to_owned(), "y"),
        (code.replace("return b", "return a"), "x"),
    ] {
        p.write("p.c", &body)?;
        p.build(false)?;
        for name in ["run", "local"] {
            expect_inputs(&p, "p.c", name, &[expected])?;
        }
        expect_inputs(&p, "p.c", "separate", &["x"])?;
    }
    Ok(())
}

#[test]
fn typed_injection_and_injected_fields_do_not_cross_provider_namespaces() -> TestResult {
    let p = Project::new()?;
    p.write(
        "S.java",
        r#"interface Store {int save(int x,int y);}
@Service class Real implements Store {public int save(int x,int y){return y;}}
class C {@Autowired Store store; int run(int x,int y){return store.save(x,y);}}"#,
    )?;
    p.write(
        "s.ts",
        r#"@Injectable() class Store {save(x:number,y:number){return x;}}
function run(x:number,y:number){return inject('Store').save(x,y);}
class Client {private svc=inject(Store); call(x:number,y:number){return this.svc.save(x,y);}}
"#,
    )?;
    p.build(false)?;
    expect_inputs(&p, "S.java", "C::run", &["y"])?;
    expect_inputs(&p, "s.ts", "Client::call", &["x"])?;
    expect_inputs(&p, "s.ts", "run", &["x"])
}

#[test]
fn closures_and_inline_aggregates_keep_only_the_observed_payload() -> TestResult {
    let p = Project::new()?;
    p.write(
        "main.py",
        r#"def invoke(fn,x,y):return fn(x,y)
def local(x,y):
    f=lambda a,b: b
    return f(x,y)
def callback(x,y):return invoke(lambda a,b: b,x,y)
def captured(x,y):
    f=lambda a:y
    return f(x)
def pick(m):return m['left']
def projection(x,y):return pick({'left':x,'right':y})
def choose(x,y):return x if True else y
def keyed(x,y):
    key='left'
    d={'left':y,'right':x}
    return d[key]
"#,
    )?;
    p.write(
        "main.ts",
        r#"function first(v:{a:number,b:number}){return v.a;}
function inline(x:number,y:number){return first({a:x,b:y});}
function local(x:number,y:number){const f=(a:number,b:number)=>b;return f(x,y);}
function capture(x:number,y:number){const f=(a:number)=>y;return f(x);}
"#,
    )?;
    p.build(false)?;
    for (name, arg) in [
        ("local", "y"),
        ("callback", "y"),
        ("captured", "y"),
        ("keyed", "y"),
        ("projection", "x"),
        ("choose", "x"),
    ] {
        expect_inputs(&p, "main.py", name, &[arg])?;
    }
    for (name, arg) in [("inline", "x"), ("local", "y"), ("capture", "y")] {
        expect_inputs(&p, "main.ts", name, &[arg])?;
    }
    Ok(())
}

#[test]
fn scoped_service_registration_tracks_constructor_injection() -> TestResult {
    let p = Project::new()?;
    let code = r#"interface IData {int Pick(int x,int y);}
class Real:IData {public int Pick(int x,int y){return y;}}
class Other:IData {public int Pick(int x,int y){return x;}}
class Client {
    private readonly IData svc;
    public Client(IData s){this.svc=s;}
    public int Run(int x,int y){return svc.Pick(x,y);}
}
class App{void Init(IServiceCollection services){services.AddScoped<IData,Real>();}}
"#;
    for (class, expected) in [("Real", "y"), ("Other", "x")] {
        p.write(
            "Svc.cs",
            &code.replace("IData,Real", &format!("IData,{class}")),
        )?;
        p.build(false)?;
        expect_inputs(&p, "Svc.cs", "Client::Run", &[expected])?;
    }
    Ok(())
}

#[test]
fn callback_field_paths_retract_independently_from_the_enclosing_invocation() -> TestResult {
    let p = Project::new()?;
    let code = r#"class Box: pass
def get(o):return o.left
def apply(cb, arg):return cb(arg)
def run(x,y):
    o=Box()
    o.left=x
    o.right=y
    return apply(get,o)
"#;
    for (member, expected) in [("left", "x"), ("right", "y")] {
        p.write(
            "call.py",
            &code.replace("return o.left", &format!("return o.{member}")),
        )?;
        p.build(false)?;
        expect_inputs(&p, "call.py", "run", &[expected])?;
    }
    Ok(())
}
