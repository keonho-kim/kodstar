# KodStar

<p align="center">
  <img src="docs/assets/kodstar-boot-logo.png" width="420" alt="KodStar" />
</p>

Find a definition, trace its callers, and check what a change might affect. KodStar runs locally from the terminal or an MCP client.

## Install

**Upgrading from 0.2.x?** Stop KodStar sessions and install over the existing binary. Running the old `uninstall` command can delete checkpoints. Keep any project-local `.kodstar/` directory private. The new version leaves it untouched.

Download the [release archive](https://github.com/keonho-kim/kodstar/releases/latest) for macOS 26+ on Apple Silicon or Linux x86-64. Verify it against `SHA256SUMS`, extract it, and run this from the extracted directory.

```sh
./install.sh --binary ./kodstar
```

Open a new terminal or use the PATH command printed by the installer. To build from source, see the [build guide](docs/development.md).

For each project indexed by 0.2.x, run `kodstar cache clean --root .` and then `kodstar init` from its root with the new binary.

## Quick start

Run these commands at the root of the project you want to explore.

```sh
kodstar init
kodstar overview
kodstar search checkout
```

The first `init` asks you to confirm the project directory. KodStar keeps the index and file metadata under `~/.kodstar/`. It leaves your project files untouched. See [cache management](kodstar-spec.md#설정과-데이터-관리) if an existing index is incompatible.

## Trace a call

Suppose `checkout` calls `subtotal` in `src/cart.py`. Substitute the path and names from your search results.

| Question | Command |
|---|---|
| What does this file define? | `kodstar symbols src/cart.py` |
| What does `checkout` use? | `kodstar deps src/cart.py checkout` |
| Where is `subtotal` used? | `kodstar refs src/cart.py subtotal --sites` |
| Which callers might a change affect? | `kodstar impact src/cart.py subtotal` |
| How are the two functions connected? | `kodstar path 'src/cart.py::checkout' 'src/cart.py::subtotal'` |

Queries check saved files for changes by default. Use `--no-refresh` to read the stored index immediately, or run `kodstar watch` in a separate terminal to keep it up to date.

## Check the impact of a change

Before editing, use `impact` to find code that depends on the file or a specific symbol. To narrow the results to direct callers, filter by relation and depth.

```sh
kodstar impact src/cart.py
kodstar impact src/cart.py subtotal --relation calls --depth 1
```

After saving your edit, run the query again. Add `--verify` to check file contents. Impact results follow static relationships and may include code that never runs.

## Connect a tool

For scripts, run `kodstar refs src/cart.py subtotal --format json`. For an MCP client, configure `kodstar` as the executable with these arguments, replacing the project path.

```json
["serve", "--protocol", "mcp", "--transport", "stdio", "--root", "/path/to/project"]
```

The default MCP scope, `current`, supports code queries and status checks. See [the integration guide](docs/integrations.md) for project management permissions and HTTP setup.

Run `kodstar --help` or `kodstar refs --help` for more examples.

## Performance vs. Graphify

In an earlier benchmark using a **0.2.2-based build** on [523 Rust files](https://github.com/keonho-kim/kodstar/tree/8fb5d341e5dc68fefe1c8a00e938591d0022435d/crates/kodstar-core/src), KodStar was **1.2× to 34.6× faster** than Graphify across four operations. Its peak RSS was **73.5% to 88.1% lower**.

| Operation | KodStar time | Graphify time | Speedup | KodStar peak RSS | Graphify peak RSS | RSS reduction |
|---|---:|---:|---:|---:|---:|---:|
| Build the first index | 1.80 s | 2.19 s | 1.2× | 45.6 MiB | 382.1 MiB | 88.1% |
| Reindex after renaming a function and updating callers | 72.4 ms | 815.3 ms | 11.3× | 24.1 MiB | 127.6 MiB | 81.1% |
| Reindex after changing a constant in the function body | 23.4 ms | 808.5 ms | 34.6× | 20.8 MiB | 127.7 MiB | 83.7% |
| Find a two-hop call path in the saved graph | 19.1 ms | 244.1 ms | 12.8× | 17.9 MiB | 67.6 MiB | 73.5% |

We tested the KodStar `dist` build and Graphify 0.9.130 (`--no-cluster`) on an Apple M1 Max. Both tools returned matching two-hop paths before and after each edit, though their graphs differ in scope.

We measured CLI wall time and peak resident set size (RSS) separately. The table shows medians from six runs per tool, each with a fresh index and three path queries (18 queries total). Peak RSS is the highest sampled sum across the CLI and its workers. Shared pages can count more than once.

[CLI and settings](kodstar-spec.md) · [Architecture](docs/architecture.md) · [Development](docs/development.md) · [Licenses](LICENSES)
