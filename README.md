<p align="center">
  <img src="docs/assets/kodstar-boot-logo.png" width="320" alt="KodStar" />
</p>

<h1 align="center">KodStar</h1>
<p align="center">Trace callers and check the impact of code changes locally, from the CLI or an MCP client.</p>
<p align="center">
  <a href="#install">Install</a> ·
  <a href="#quick-start">Quick start</a> ·
  <a href="#explore-a-project">CLI</a> ·
  <a href="#connect-an-mcp-client">MCP</a> ·
  <a href="https://github.com/keonho-kim/kodstar/releases/latest">Releases</a>
</p>

## Performance vs. Graphify

On [523 Rust files](https://github.com/keonho-kim/kodstar/tree/8fb5d341e5dc68fefe1c8a00e938591d0022435d/crates/kodstar-core/src), KodStar built the index in **566 ms** and found a two-hop call path in **9.3 ms**. The table reports the first observation for each operation on an Apple M1 Max, with KodStar 0.3.0 and Graphify 0.9.136.

| Operation | KodStar | Graphify | Speedup | Peak RSS, KodStar / Graphify |
|---|---:|---:|---:|---:|
| First index | 566 ms | 3,268 ms | **5.8×** | 58.7 / 375.9 MiB |
| Rename a function and update its call | 43.2 ms | 2,455 ms | **56.8×** | 17.2 / 126.9 MiB |
| Edit a constant in the function body | 13.7 ms | 824 ms | **60.2×** | 12.0 / 134.5 MiB |
| Find a saved two-hop path | 9.3 ms | 278 ms | **29.8×** | 9.8 / 66.9 MiB |

In a benchmark of 18 open-source projects before the current C/C++ parser, the source build finished first on **13** and used less peak memory on **17**. KodStar indexed **LangChain** in 8.03 s and Graphify in 15.62 s.

<details>
<summary>Workload, commands, and measurement details</summary>

We ran the [KodStar 0.3.0 release](https://github.com/keonho-kim/kodstar/releases/tag/v0.3.0) and [Graphify 0.9.136](https://pypi.org/project/graphifyy/0.9.136/) (CPython 3.13.18) on an Apple M1 Max running macOS 27.3.1. Each tool indexed a separate copy of the [same 523 Rust files](https://github.com/keonho-kim/kodstar/tree/8fb5d341e5dc68fefe1c8a00e938591d0022435d/crates/kodstar-core/src). Only `.rs` files were included, with paths relative to `src`.

| Task | KodStar | Graphify |
|---|---|---|
| Build or update | `kodstar init --yes --verbose false --format json` | `graphify update . --no-cluster` |
| Follow calls in the saved graph | `kodstar path "${file}::tokens" "${file}::digits" --direction out --no-refresh --verbose false --format json` | `graphify path 'tokens()' 'digits()' --directed` |

With `file=infrastructure/formats/auxiliary/go_tokens.rs`, we renamed `quoted_value` and its call to `read_quoted_value`, then changed the radix in `digits(chars, 16, 2, 0)` from 16 to 10. We checked the directed path after the initial build and each edit. Both tools found `tokens → quoted_value → digits` and the renamed path. The body edit kept the edges unchanged.

We used a fresh index for each tool and kept OS caches warm. The path row uses the first query before edits. Wall time includes CLI startup, output collection, and exit. The Rust table reports the first separate memory measurement using the larger of the CLI's peak RSS and the highest sampled sum of the CLI and its workers. Shared pages may be counted more than once.

The tools differ in graph coverage. KodStar analyzed 523 files and reported unresolved references. Graphify reported six files without extracted symbols. These figures cover local code extraction and lookup. They do not measure accuracy or LLM processing.

</details>

<details>
<summary>Earlier benchmark across 18 languages and open-source projects</summary>

Each project links to the tested commit. Both tools received separate copies of the same tracked files for one language, including tests. We used the build commands above with fresh indexes. The measured source build (Cargo `dist` profile, before the current source-only C/C++ parser) and Graphify 0.9.136 each ran once per project on the same M1 Max. Wall time includes startup and exit. Peak RSS is the larger of the CLI peak and the combined RSS of the CLI and workers sampled every 6 ms. Shared pages may be counted more than once. The 0.3.0 column comes from an earlier run on the same inputs. Small differences can reflect machine load.

K / G means KodStar / Graphify. File counts show KodStar files analyzed / Graphify files scanned. Peak RSS is in MiB, in the same order. A scanned file can yield no symbols. The tools apply different filters and extract different relationships.

| Language · project | Input | Files (K / G) | KodStar 0.3.0 | KodStar source | Graphify | Peak RSS (K / G) |
|---|---:|---:|---:|---:|---:|---:|
| Python · [LangChain](https://github.com/langchain-ai/langchain/tree/bb6a25a878527136dcb1a20507d5c20049427f96) | 2,649 | 2,649 / 2,649 | 13.84 s | 8.03 s | 15.62 s | 87.4 / 1,089.0 |
| PHP · [Laravel](https://github.com/laravel/framework/tree/1e10b714048677b3d3397ea9e733a9339bfb5466) | 3,181 | 3,170† / 3,181‡ | 38.80 s | 16.16 s | 14.06 s | 122.5 / 1,281.1 |
| JavaScript · [Fastify](https://github.com/fastify/fastify/tree/6c14896e67dd299ce277d667f220ceb23b20d277) | 270 | 265 / 265 | 1.80 s | 1.19 s | 2.11 s | 53.9 / 392.8 |
| Go · [Gin](https://github.com/gin-gonic/gin/tree/0f09c3a9b4626d9fe9979cf4d0521d6ae32ab646) | 99 | 99 / 99 | 0.75 s | 0.59 s | 1.02 s | 32.6 / 218.8 |
| Rust · [Serde](https://github.com/serde-rs/serde/tree/0db9b3b504bcb0a7fa9cf001429869519afd3e9a) | 208 | 208 / 208 | 0.45 s | 0.44 s | 1.43 s | 44.8 / 285.9 |
| TypeScript · [Zod](https://github.com/colinhacks/zod/tree/19c40d2072288b4cafec851e9d056a72a88e5973) | 515 | 515 / 515 | 5.75 s | 2.30 s | 3.11 s | 79.1 / 750.1 |
| C · [libuv](https://github.com/libuv/libuv/tree/9e40720a0cdfd99970eacc43b39fa1404c6df38d) | 378 | 377† / 378‡ | 68.06 s | 23.52 s | 1.71 s | 112.6 / 533.5 |
| C++ · [spdlog](https://github.com/gabime/spdlog/tree/6d9805df3f588402b17073dcd13eb569ceda864d) | 153 | 153† / 153‡ | >180 s (timeout) | 231.57 s | 1.61 s | 452.5 / 303.7 |
| C# · [Dapper](https://github.com/DapperLib/Dapper/tree/eb47546a408bbf6c178bda4f04dc205bc51ffbfe) | 157 | 157† / 157 | 1.08 s | 1.11 s | 1.90 s | 59.3 / 315.8 |
| Java · [JUnit](https://github.com/junit-team/junit-framework/tree/7a02daed5dae84f8b924995a3ea02451591be754) | 1,813 | 1,813† / 1,813‡ | 10.07 s | 7.52 s | 9.27 s | 79.6 / 834.9 |
| Kotlin · [Ktor](https://github.com/ktorio/ktor/tree/6f3b9da6d643ca1dea6ace1dcaf6f37f081daad3) | 2,616 | 2,616† / 2,616‡ | 14.10 s | 9.98 s | 9.04 s | 98.9 / 807.0 |
| Swift · [Alamofire](https://github.com/Alamofire/Alamofire/tree/6c2892ea5adb5a03fa81c510933dd782c5ddd9cb) | 101 | 101† / 101 | 1.86 s | 1.49 s | 1.49 s | 40.0 / 400.1 |
| Ruby · [Rack](https://github.com/rack/rack/tree/da90464e3fa93e3cb49dc2d4ede798e6c6b70b4f) | 95 | 95 / 95 | 6.00 s | 0.59 s | 1.19 s | 37.8 / 211.5 |
| Scala · [cats-effect](https://github.com/typelevel/cats-effect/tree/de84c01f76b2f42fcee9d43aba66c82992add103) | 457 | 457 / 457 | 3.17 s | 1.95 s | 1.99 s | 62.9 / 397.9 |
| Elixir · [Phoenix](https://github.com/phoenixframework/phoenix/tree/79fdbb5ed552854d24364fd32a3f84dd715f4c72) | 207 | 207 / 207 | 1.20 s | 1.07 s | 1.16 s | 44.0 / 314.1 |
| Erlang · [hackney](https://github.com/benoitc/hackney/tree/69d7e7adbbf3d4ec26b5f05543793ca576f65a00) | 154 | 154 / 154 | 1.00 s | 0.93 s | 1.52 s | 50.8 / 302.3 |
| Common Lisp · [Hunchentoot](https://github.com/edicl/hunchentoot/tree/65a3a3cca7e6e91fb068efc2ef8069b5c78ee91f) | 30 | 30 / 30 | 0.46 s | 0.44 s | 0.65 s | 21.2 / 58.6 |
| Zig · [http.zig](https://github.com/karlseguin/http.zig/tree/1bb71ff128a044b1645df91046473c38abbf965c) | 33 | 33 / 33 | 0.26 s | 0.24 s | 0.87 s | 29.8 / 193.6 |

† KodStar reported a partial index. ‡ Graphify reported syntax warnings.

- Laravel includes malformed Blade fixtures. KodStar reported two failed files and one partially parsed file. Graphify reported two syntax warnings and 184 files without symbols.
- Graphify used the optional Erlang and Common Lisp parsers from `graphifyy[erlang,commonlisp]`.

</details>

## Install

KodStar ships as a single executable with a local SQLite index and an MCP server. No database service or API key is required.

**Upgrading to 0.4.0?** Stop KodStar watchers and servers, then install over the existing binary. If you use 0.2.x, keep project-local `.kodstar/` directories private and avoid the old `uninstall` command. It can delete checkpoints.

| Platform | Release archive |
|---|---|
| macOS 26+ · Apple Silicon | [kodstar-aarch64-apple-darwin.tar.gz](https://github.com/keonho-kim/kodstar/releases/latest/download/kodstar-aarch64-apple-darwin.tar.gz) |
| Linux · x86-64 | [kodstar-x86_64-unknown-linux-gnu.tar.gz](https://github.com/keonho-kim/kodstar/releases/latest/download/kodstar-x86_64-unknown-linux-gnu.tar.gz) |

Verify your download against [SHA256SUMS](https://github.com/keonho-kim/kodstar/releases/latest/download/SHA256SUMS), extract it, and run `./install.sh --binary ./kodstar` in the extracted directory. Or use the commands below.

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
  base=https://github.com/keonho-kim/kodstar/releases/latest/download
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

KodStar 0.4.0 uses index format 22. To rebuild an older index, run these commands with the new CLI in each affected project root.

```sh
kodstar cache clean --root .
kodstar init
kodstar doctor
```

This rebuilds the analysis cache under `~/.kodstar/` and leaves project files untouched. See the [build guide](docs/development.md) to compile from source.

## Quick start

From your project root, confirm the directory when prompted and explore its most referenced symbols.

```sh
kodstar init
kodstar overview
kodstar search checkout
```

Replace `checkout` with a name from your project. KodStar respects Git ignore rules and stores its index under `~/.kodstar/`.

### Trace a C or C++ call

```sh
kodstar init
kodstar explain src/main.cpp main
```

KodStar parses source files and headers directly. It follows local includes and uses visible declarations, argument types, and receiver types to narrow down calls. Build flags and SDK headers are outside the analysis. Use `explain` to check which targets are candidates.

For supported local macros, several calls can point to the same original source range. A simple forwarder such as `#define SEND(x) deliver(x)` can suggest `deliver` as a candidate. Token pasting, arbitrary macro expansion, and template instantiation can leave calls unresolved.

Use `kodstar doctor` to locate recovered statements and unverified macros. In JSON, `coverage.partial_files` counts files with remaining syntax problems. `coverage.fragment_files` includes files with external macro candidates whose definitions are unavailable. The analysis result schema is version 3.

### Try a two-hop change

Start in a directory where you can create a new `kodstar-demo` folder. KodStar can trace these calls without running Python.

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
kodstar refs cart.py subtotal --sites
kodstar impact cart.py subtotal --relation calls
kodstar path 'cart.py::place_order' 'cart.py::subtotal' --direction out
```

`refs` points to the call on line 5. `impact` also finds the indirect caller, `place_order`. The last command shows how they connect.

```text
place_order → checkout → subtotal
```

Add `--depth 1` to the impact query to see only direct callers. Static analysis identifies possible effects, including paths that may never execute.

## Explore a project

| Question | Command |
|---|---|
| Which languages can KodStar analyze? | `kodstar languages` |
| What does this file define? | `kodstar symbols cart.py` |
| What does this function call? | `kodstar deps cart.py checkout --relation calls` |
| Why did a reference resolve this way? | `kodstar explain cart.py checkout` |
| What depends on this file? | `kodstar impact cart.py` |
| Did the analysis miss anything? | `kodstar doctor` |

Queries check saved files for changes by default. Use `--verify` to check content hashes, `--no-refresh` to query the saved index immediately, or `kodstar watch` in a separate terminal to keep the index current.

For scripts, use `kodstar refs cart.py subtotal --sites --format json`. Check `complete`, `truncated`, and `reasons` before relying on the results. Run `kodstar refs --help` for command-specific options.

## Connect an MCP client

Initialize the project first. For clients that use an `mcpServers` configuration, replace the root below with the absolute path to your project.

```json
{
  "mcpServers": {
    "kodstar": {
      "command": "kodstar",
      "args": ["serve", "--protocol", "mcp", "--transport", "stdio", "--root", "/absolute/path/to/project"]
    }
  }
}
```

If your client cannot find `kodstar`, set `command` to the full path printed by `command -v kodstar`. The default `current` scope supports code queries and status checks. Try asking your agent to find every caller of `subtotal` and show the path from `place_order`.

See the [integration guide](docs/integrations.md) for HTTP, SSE, access levels, and JSONL.

[CLI and settings](kodstar-spec.md) · [Architecture](docs/architecture.md) · [Development](docs/development.md) · [Licenses](LICENSES)
