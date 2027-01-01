<p align="center">
  <img src="docs/assets/kodstar-boot-logo.png" width="320" alt="KodStar" />
</p>

<h1 align="center">KodStar</h1>
<p align="center">Map a codebase, trace change impact and review unused code locally from the CLI or an MCP client.</p>
<p align="center">
  <a href="#install">Install</a> ·
  <a href="#quick-start">Quick start</a> ·
  <a href="#explore-a-project">CLI</a> ·
  <a href="#connect-an-mcp-client">MCP</a> ·
  <a href="https://github.com/keonho-kim/kodstar/releases/tag/v0.0.0a20270101">Alpha release</a>
</p>

## Performance vs. Graphify

**January 1, 2027** · 72 projects · 18 languages · Apple M1 Max · macOS 27.3.1

KodStar indexed all 72 projects and finished faster on **54 of 72**. The median per-project speedup was **1.49×**. KodStar used less peak memory on all 72 projects, with a median reduction of **89.2%**.

Total indexing time was **8.0% shorter**. Both tools ran once per project on fresh copies. The totals include seven partial KodStar indexes.

| Fresh index · 72 projects | KodStar | Graphify |
|---|---:|---:|
| Median time per project | 1.60 s | 2.12 s |
| Median peak RSS | 49.3 MiB | 470.8 MiB |
| Total time | 233.47 s | 253.81 s |

### Eight largest projects by tracked file count

Read each pair as **KodStar / Graphify**. The speed multiplier names the faster tool. RSS saved is KodStar’s reduction relative to Graphify.

† Partial KodStar index · ‡ Graphify syntax warnings

| Project · version | Time (s) | Faster tool | Peak RSS (MiB) | RSS saved |
|---|---:|---:|---:|---:|
| C · [curl](https://github.com/curl/curl) 8.25.0-DEV | 21.20† / 8.39‡ | **Graphify 2.53×** | 73.5 / 939.4 | 92% |
| PHP · [Laravel](https://github.com/laravel/framework) 13.50.0 | 11.37† / 15.45‡ | **KodStar 1.36×** | 97.8 / 1321.9 | 93% |
| Kotlin · [Ktor](https://github.com/ktorio/ktor) 3.7.0-SNAPSHOT | 9.62 / 12.11‡ | **KodStar 1.26×** | 74.5 / 860.2 | 91% |
| Python · [FastAPI](https://github.com/fastapi/fastapi) 0.170.8 | 2.91 / 9.60 | **KodStar 3.30×** | 54.7 / 857.0 | 94% |
| Python · [LangChain](https://github.com/langchain-ai/langchain) 1.7.1 | 10.79 / 16.11 | **KodStar 1.49×** | 65.3 / 1096.8 | 94% |
| TypeScript · [NestJS](https://github.com/nestjs/nest/tree/v12.8.0) 12.8.0 | 8.82 / 9.43 | **KodStar 1.07×** | 68.9 / 1110.1 | 94% |
| Java · [JUnit](https://github.com/junit-team/junit-framework) 6.2.0-SNAPSHOT | 7.79 / 12.77‡ | **KodStar 1.64×** | 65.7 / 871.9 | 92% |
| Java · [MyBatis](https://github.com/mybatis/mybatis-3) 3.6.1-SNAPSHOT | 5.12 / 5.66 | **KodStar 1.11×** | 49.6 / 725.1 | 93% |

<details>
<summary>Remaining 64 projects by language</summary>

| Project · version | Time (s) | Faster tool | Peak RSS (MiB) | RSS saved |
|---|---:|---:|---:|---:|
| C · [Libevent](https://github.com/libevent/libevent) 2.2.2-alpha | 2.17 / 1.63‡ | **Graphify 1.33×** | 60.7 / 568.5 | 89% |
| C · [libuv](https://github.com/libuv/libuv) 1.53.1-dev | 2.17 / 2.02‡ | **Graphify 1.07×** | 51.8 / 598.9 | 91% |
| C · [zlib](https://github.com/madler/zlib/tree/v1.4) 1.4 | 0.64 / 1.45‡ | **KodStar 2.26×** | 55.5 / 347.3 | 84% |
| C# · [Dapper](https://github.com/DapperLib/Dapper) 2.1.100+ | 0.75 / 2.17‡ | **KodStar 2.91×** | 43.8 / 319.8 | 86% |
| C# · [Json.NET](https://github.com/JamesNK/Newtonsoft.Json/tree/13.0.4) 13.0.4 | 4.52 / 4.95‡ | **KodStar 1.09×** | 88.7 / 965.4 | 91% |
| C# · [Mapster](https://github.com/MapsterMapper/Mapster) v10.0.8 | 0.69 / 2.29 | **KodStar 3.30×** | 34.7 / 294.9 | 88% |
| C# · [Serilog](https://github.com/serilog/serilog) 4.4.2 | 1.45 / 3.52‡ | **KodStar 2.42×** | 49.2 / 676.4 | 93% |
| C++ · [Catch2](https://github.com/catchorg/Catch2) 3.16.1 | 3.51 / 3.11‡ | **Graphify 1.13×** | 59.5 / 632.4 | 91% |
| C++ · [cpp-httplib](https://github.com/yhirose/cpp-httplib) 0.73.0 | 6.05 / 15.72‡ | **KodStar 2.60×** | 91.6 / 1026.0 | 91% |
| C++ · [fmt](https://github.com/fmtlib/fmt/tree/12.2.1) 12.2.1 | 7.54 / 4.57‡ | **Graphify 1.65×** | 64.6 / 589.4 | 89% |
| C++ · [spdlog](https://github.com/gabime/spdlog) 1.17.0 | 1.56 / 1.95‡ | **KodStar 1.25×** | 52.7 / 314.4 | 83% |
| Common Lisp · [Clack](https://github.com/fukamachi/clack) 2.1.0 | 0.12 / 0.63 | **KodStar 5.21×** | 17.5 / 60.5 | 71% |
| Common Lisp · [Dexador](https://github.com/fukamachi/dexador) 0.9.16 | 0.37 / 0.44 | **KodStar 1.18×** | 23.0 / 60.8 | 62% |
| Common Lisp · [Hunchentoot](https://github.com/edicl/hunchentoot) 1.3.1 | 0.42 / 0.48 | **KodStar 1.12×** | 22.1 / 61.2 | 64% |
| Common Lisp · [Quicklisp](https://github.com/quicklisp/quicklisp-client/tree/version-2021-02-13) 2021-02-13 | 2.79 / 0.72 | **Graphify 3.90×** | 58.8 / 199.7 | 71% |
| Elixir · [Absinthe](https://github.com/absinthe-graphql/absinthe) v1.14.2 | 0.99 / 1.52 | **KodStar 1.54×** | 29.5 / 312.4 | 91% |
| Elixir · [Ecto](https://github.com/elixir-ecto/ecto) 3.15.0 | 3.07 / 1.05 | **Graphify 2.91×** | 45.0 / 476.3 | 91% |
| Elixir · [Elixir](https://github.com/elixir-lang/elixir/tree/v1.20.5) 1.20.5 | 15.19 / 3.54 | **Graphify 4.30×** | 68.5 / 859.2 | 92% |
| Elixir · [Phoenix](https://github.com/phoenixframework/phoenix) 1.9.0-dev | 2.43 / 1.59 | **Graphify 1.53×** | 41.4 / 561.0 | 93% |
| Erlang · [Cowboy](https://github.com/ninenines/cowboy/tree/2.23.0) 2.23.0 | 1.16 / 1.17 | **KodStar 1.01×** | 49.3 / 371.8 | 87% |
| Erlang · [Hackney](https://github.com/benoitc/hackney) 4.15.2 | 1.20 / 1.19 | **Graphify 1.00×** | 41.7 / 356.4 | 88% |
| Erlang · [PropEr](https://github.com/proper-testing/proper) 1.5.0 | 0.75 / 0.96 | **KodStar 1.27×** | 34.5 / 188.4 | 82% |
| Erlang · [Telemetry](https://github.com/beam-telemetry/telemetry) v1.4.3 | 0.07 / 0.41 | **KodStar 5.47×** | 18.1 / 60.2 | 70% |
| Go · [Echo](https://github.com/labstack/echo) 5.5.0 | 1.62 / 1.31 | **Graphify 1.23×** | 42.3 / 358.8 | 88% |
| Go · [Fiber](https://github.com/gofiber/fiber/tree/v3.8.0) 3.8.0 | 20.84 / 5.04 | **Graphify 4.13×** | 79.3 / 1059.5 | 93% |
| Go · [Gin](https://github.com/gin-gonic/gin) v1.13.0 | 0.97 / 1.15 | **KodStar 1.18×** | 42.4 / 220.6 | 81% |
| Go · [Testify](https://github.com/stretchr/testify) v1.12.1+ | 1.21 / 1.14 | **Graphify 1.06×** | 36.2 / 227.3 | 84% |
| Java · [Guice](https://github.com/google/guice) 7.0.1-SNAPSHOT | 3.70 / 5.53 | **KodStar 1.49×** | 50.3 / 693.3 | 93% |
| Java · [Retrofit](https://github.com/square/retrofit/tree/3.0.0) 3.0.0 | 2.78† / 4.89‡ | **KodStar 1.76×** | 82.0 / 624.5 | 87% |
| JavaScript · [Express](https://github.com/expressjs/express/tree/v5.3.0) 5.3.0 | 0.41 / 1.45 | **KodStar 3.52×** | 28.7 / 211.5 | 86% |
| JavaScript · [Fastify](https://github.com/fastify/fastify) 6.0.0-rc.0 | 1.29† / 2.44 | **KodStar 1.88×** | 45.5 / 590.5 | 92% |
| JavaScript · [Koa](https://github.com/koajs/koa) 3.3.1 | 0.28 / 1.37‡ | **KodStar 4.80×** | 28.1 / 210.1 | 87% |
| JavaScript · [Preact](https://github.com/preactjs/preact) 11.3.0 | 0.86 / 2.47‡ | **KodStar 2.86×** | 45.7 / 375.7 | 88% |
| Kotlin · [Arrow](https://github.com/arrow-kt/arrow) 2.4.0 | 2.11 / 3.03‡ | **KodStar 1.44×** | 65.6 / 579.5 | 89% |
| Kotlin · [kotlinx.coroutines](https://github.com/Kotlin/kotlinx.coroutines) 1.12.0-rc01 | 3.52 / 3.84‡ | **KodStar 1.09×** | 62.5 / 716.9 | 91% |
| Kotlin · [OkHttp](https://github.com/square/okhttp/tree/parent-5.5.1) 5.5.1 | 2.58 / 3.49‡ | **KodStar 1.35×** | 59.8 / 798.3 | 93% |
| PHP · [Composer](https://github.com/composer/composer/tree/2.11.4) 2.11.4 | 2.53 / 3.78 | **KodStar 1.49×** | 52.8 / 851.7 | 94% |
| PHP · [Slim](https://github.com/slimphp/Slim) 4.16.3 | 0.38 / 1.29 | **KodStar 3.41×** | 28.7 / 207.6 | 86% |
| PHP · [Symfony HttpFoundation](https://github.com/symfony/http-foundation) v8.2.3+ | 0.65 / 1.71 | **KodStar 2.61×** | 35.2 / 294.0 | 88% |
| Python · [LangGraph](https://github.com/langchain-ai/langgraph) 1.3.6 | 4.76† / 7.74 | **KodStar 1.63×** | 72.6 / 982.3 | 93% |
| Python · [Requests](https://github.com/psf/requests/tree/v2.34.2) 2.34.2 | 0.27 / 1.38 | **KodStar 5.12×** | 29.0 / 193.8 | 85% |
| Ruby · [dry-monads](https://github.com/dry-rb/dry-monads) 1.11.1 | 0.23 / 0.80‡ | **KodStar 3.49×** | 27.0 / 69.0 | 61% |
| Ruby · [dry-validation](https://github.com/dry-rb/dry-validation) 1.12.0 | 0.16 / 0.63 | **KodStar 3.82×** | 20.8 / 62.4 | 67% |
| Ruby · [Rack](https://github.com/rack/rack) 3.2.0 | 0.50† / 1.13‡ | **KodStar 2.26×** | 37.4 / 214.5 | 83% |
| Ruby · [Sinatra](https://github.com/sinatra/sinatra/tree/v4.2.2) 4.2.2 | 0.60 / 1.19 | **KodStar 1.98×** | 33.6 / 205.9 | 84% |
| Rust · [Axum](https://github.com/tokio-rs/axum) 0.8.9 | 1.33 / 2.13 | **KodStar 1.61×** | 36.0 / 332.6 | 89% |
| Rust · [Rayon](https://github.com/rayon-rs/rayon) 1.12.0 | 0.50 / 1.58 | **KodStar 3.13×** | 41.2 / 264.7 | 84% |
| Rust · [ripgrep](https://github.com/BurntSushi/ripgrep/tree/16.0.0) 16.0.0 | 0.84 / 1.62 | **KodStar 1.93×** | 43.3 / 433.1 | 90% |
| Rust · [Serde](https://github.com/serde-rs/serde) 1.0.230 | 0.50 / 1.40 | **KodStar 2.80×** | 42.5 / 281.8 | 85% |
| Scala · [Cats](https://github.com/typelevel/cats) v2.13.0+ | 8.19 / 3.39 | **Graphify 2.41×** | 52.2 / 656.0 | 92% |
| Scala · [Cats Effect](https://github.com/typelevel/cats-effect) v3.7.0+ | 1.61 / 2.10 | **KodStar 1.30×** | 47.0 / 465.1 | 90% |
| Scala · [http4s](https://github.com/http4s/http4s/tree/v0.23.39) 0.23.39 | 2.09 / 5.53 | **KodStar 2.65×** | 53.1 / 647.2 | 92% |
| Scala · [sttp](https://github.com/softwaremill/sttp) v4.2.0+ | 1.56 / 2.71 | **KodStar 1.74×** | 44.0 / 393.4 | 89% |
| Swift · [Alamofire](https://github.com/Alamofire/Alamofire) 5.12.2 | 1.50 / 2.46 | **KodStar 1.64×** | 54.0 / 721.0 | 93% |
| Swift · [Kingfisher](https://github.com/onevcat/Kingfisher/tree/8.18.0) 8.18.0 | 1.12 / 1.62 | **KodStar 1.45×** | 45.0 / 507.1 | 91% |
| Swift · [RxSwift](https://github.com/ReactiveX/RxSwift/tree/6.10.2) 6.10.2 | 2.76 / 3.11 | **KodStar 1.13×** | 59.8 / 754.9 | 92% |
| Swift · [Vapor](https://github.com/vapor/vapor) 5.0.0-beta.7 | 2.23 / 2.11 | **Graphify 1.06×** | 40.4 / 465.2 | 91% |
| TypeScript · [Hono](https://github.com/honojs/hono) v5.0.7 | 1.83 / 3.46‡ | **KodStar 1.89×** | 54.0 / 698.8 | 92% |
| TypeScript · [tRPC](https://github.com/trpc/trpc) 11.37.2 | 5.91† / 5.75 | **Graphify 1.03×** | 59.1 / 891.5 | 93% |
| TypeScript · [Zod](https://github.com/colinhacks/zod) 4.6.7 | 2.09 / 3.82 | **KodStar 1.82×** | 65.0 / 878.8 | 93% |
| Zig · [http.zig](https://github.com/karlseguin/http.zig) 0.0.0 | 0.27 / 0.95 | **KodStar 3.55×** | 29.5 / 191.9 | 85% |
| Zig · [raylib-zig](https://github.com/raylib-zig/raylib-zig) 6.2.0 | 1.60 / 1.51‡ | **Graphify 1.06×** | 55.2 / 370.8 | 85% |
| Zig · [ZLS](https://github.com/zigtools/zls/tree/0.17.1) 0.17.1 | 0.52 / 0.94 | **KodStar 1.80×** | 43.8 / 402.8 | 89% |
| Zig · [zqlite.zig](https://github.com/karlseguin/zqlite.zig) 0.0.1 | 7.50 / 4.24‡ | **Graphify 1.77×** | 75.5 / 494.3 | 85% |

</details>

<details>
<summary>How we measured and what the tools missed</summary>

We ran projects sequentially on clean copies of 55,133 tracked regular files with isolated home directories and default workers. We ran KodStar first and Graphify second in separate passes. We did not clear the OS cache between runs. Versions use release tags or package declarations. A trailing `+` marks a checkout newer than the listed tag.

- KodStar v0.0.0a20270101 (local `dist` build) ran `kodstar init --yes --format json`.
- [Graphify 0.9.139](https://pypi.org/project/graphifyy/0.9.139/) ran `graphify update . --no-cluster` on CPython 3.13.18 with the Erlang, Common Lisp and SQL extras.

Wall time includes startup and exit. Peak RSS comes from macOS `/usr/bin/time -l`. For Graphify we also sampled the combined RSS of the CLI and its workers about every 6 ms and used the larger peak. Shared pages may count more than once. We calculated speedup and RSS savings per project before rounding, then took the median of each metric.

Retrofit, LangGraph, tRPC and Fastify referenced unavailable TypeScript configurations. curl used an external macro without its header. Laravel and Rack contained malformed or non-executable fixtures.

Graphify reported syntax warnings on 499 files across 25 projects and extracted no symbols from 3,549 code files. Partial results count toward timing. The tools select different files and relationships, so the timings alone cannot establish analysis accuracy.

</details>

## Install

**Alpha · v0.0.0a20270101** · Commands and index formats may change between builds.

KodStar ships as a single executable with a local SQLite index and an MCP server. No database service or API key is required.

**Upgrading?** Stop watchers and servers before replacing the binary. If you have checkpoints from an older release, keep a private copy outside the checkout. The old `uninstall` command can delete those checkpoints.

| Platform | Release archive |
|---|---|
| macOS 26+ · Apple Silicon | [kodstar-aarch64-apple-darwin.tar.gz](https://github.com/keonho-kim/kodstar/releases/download/v0.0.0a20270101/kodstar-aarch64-apple-darwin.tar.gz) |
| Linux · x86-64 | [kodstar-x86_64-unknown-linux-gnu.tar.gz](https://github.com/keonho-kim/kodstar/releases/download/v0.0.0a20270101/kodstar-x86_64-unknown-linux-gnu.tar.gz) |

Verify your download against [SHA256SUMS](https://github.com/keonho-kim/kodstar/releases/download/v0.0.0a20270101/SHA256SUMS), extract it, and run `./install.sh --binary ./kodstar` in the extracted directory. Or use the commands below.

<details>
<summary>Download, verify, and install from the terminal</summary>

```sh
(
  set -eu
  case "$(uname -s)-$(uname -m)" in
    Darwin-arm64) archive=kodstar-aarch64-apple-darwin.tar.gz ;;
    Linux-x86_64) archive=kodstar-x86_64-unknown-linux-gnu.tar.gz ;;
    *) echo "Unsupported platform" >&2; exit 1 ;;
  esac
  work=$(mktemp -d)
  trap 'rm -rf "$work"' EXIT
  cd "$work"
  base=https://github.com/keonho-kim/kodstar/releases/download/v0.0.0a20270101
  curl -fsSLO "$base/$archive"
  curl -fsSLO "$base/SHA256SUMS"
  if command -v sha256sum >/dev/null; then
    grep -F "  $archive" SHA256SUMS | sha256sum -c -
  else
    grep -F "  $archive" SHA256SUMS | shasum -a 256 -c -
  fi
  tar -xzf "$archive"
  ./install.sh --binary ./kodstar
)
export PATH="$HOME/.local/bin:$PATH"
kodstar --version
```

</details>

See the [build guide](docs/development.md) to compile this branch from source.

## Quick start

Run these commands from your project root. Confirm the directory when prompted. Replace the example name and path with a definition from your project.

```sh
kodstar init
kodstar search map
kodstar search find checkout
kodstar search impact src/cart.py checkout
kodstar search unused
```

The map mixes large directories, links between modules and packages, frequently referenced definitions and import cycles. Use `file`, `name` and `at` from a hit to narrow the next query. Each checkout keeps its index and settings in `.kodstar/`. KodStar finds the closest initialized ancestor and skips its own data during scans.

### Try a two-hop change

Run this example in a new directory. KodStar reads the saved code without executing it.

```sh
mkdir kodstar-demo && cd kodstar-demo && cat > cart.py <<'PY'
def subtotal(prices):
    return sum(prices)

def checkout(prices):
    return subtotal(prices)

def place_order(prices):
    return checkout(prices)
PY

kodstar init
kodstar search inspect cart.py subtotal --direction in --sites
kodstar search impact cart.py subtotal --relation calls
kodstar search trace 'cart.py::place_order' 'cart.py::subtotal' --direction out
```

`inspect` points to the call on line 5. `impact` also finds the indirect caller, `place_order`. The last command shows how they connect.

```text
place_order → checkout → subtotal
```

Add `--depth 1` to the impact query to see only direct callers. Static analysis identifies possible effects, including paths that may never execute.

## Explore a project

| Question | Command |
|---|---|
| Where should I start? | `kodstar search map` |
| Does this name or concept exist? | `kodstar search find "order total"` |
| What uses a definition? | `kodstar search inspect cart.py checkout --direction in` |
| Which parameters can reach a return or field write? | `kodstar search inspect cart.py checkout --view flow` |
| Which files are connected? | `kodstar search inspect cart.py --view files` |
| What might change if I edit this file? | `kodstar search impact cart.py` |
| How are two definitions connected? | `kodstar search trace cart.py::place_order cart.py::subtotal` |
| What can I investigate for removal? | `kodstar search unused` |
| Is the index current? | `kodstar search status` |

**Before editing**, check the map and find the target. Single names use exact matching. Multiple words use ranked search. Use `--mode prefix` to complete a partial name. Inspect a file without a name for its definitions. Add a name for direct links, or `--view explain` for resolution rules and evidence such as native macro effects.

**To follow a value**, use `--view flow` on a function. A `return` row lists the parameters that can affect its result. A `write` row identifies the destination. A `control` row links a branch line to a dependent line. A `state` row lists the inputs of a reactive value. For SQL, Protobuf, GraphQL, OpenAPI and CSS tokens, a `contract` row lists the referenced declarations. Check `complete` before treating an empty list as evidence. Unknown callees, including external libraries, can leave gaps.

**To trace a UI change**, inspect the component, then follow a state value, event handler or HTTP request. Static framework links appear in the same graph as ordinary calls. Use `kodstar manage languages` to check which patterns are recognized.

```sh
kodstar search inspect Widget.tsx Widget::doubled --view flow
kodstar search inspect --view flow -- style.css --btn
```

**After editing**, save the files and rerun impact. Queries check file metadata by default. Use `--verify` to hash content or `--no-refresh` for a saved generation. Use `--evidence strict` to keep only resolved links or `--evidence all` to include uncertain ones. Check `path_evidence` for indirect impact.

**When reviewing unused code**, check each candidate and its callers before deleting anything. `incoming` counts users inside the isolated group. Mutually recursive functions can appear together. Dynamic registration, reflection and external callers can be invisible to static analysis.

CLI JSON and MCP `structuredContent` share one result. Check `generation`, `freshness`, `complete`, `truncated` and `reasons`. An unrelated issue in project-wide `coverage` can coexist with a complete answer. Use `kodstar manage doctor` for diagnostics. Code queries default to 10 rows. Use `--limit 100` to see more, `--format text` for a terminal or `--format jsonl --all` to stream full rows within the analysis limits.

## Connect an MCP client

For an MCP client that launches a local process, add this entry and replace the example path with the absolute project root.

```json
{
  "mcpServers": {
    "kodstar": {
      "command": "kodstar",
      "args": ["serve", "--root", "/absolute/path/to/project"]
    }
  }
}
```

The default connection advertises one tool, `search`. The client sends an action and its parameters. These examples use the Python project above.

```jsonl
{"action":"map"}
{"action":"find","params":{"name":"subtotal"}}
{"action":"inspect","params":{"file":"cart.py","name":"subtotal","direction":"in"}}
{"action":"impact","params":{"file":"cart.py","name":"subtotal"}}
{"action":"unused"}
```

On `not_initialized`, run `kodstar init` in the checkout and retry in the same session. Grant `--access write` only when the client needs the separate `manage` tool. See the [integration guide](docs/integrations.md) for HTTP, SSE, permissions and error handling.

[CLI and settings](kodstar-spec.md) · [Architecture](docs/architecture.md) · [Development](docs/development.md) · [Licenses](LICENSES)
