**v0.0.0a20270101** starts the KodStar alpha series. This build targets local code exploration and change-impact analysis from a terminal or an MCP client. Commands and index formats may change during the alpha.

## Getting started

Download the archive for macOS 26+ on Apple Silicon or Linux x86-64. Verify it against `SHA256SUMS`, extract it and run `./install.sh --binary ./kodstar` in the extracted directory. Run these commands from your project root.

```sh
kodstar init
kodstar search map
kodstar search find checkout
```

## What's included

- Use `search inspect`, `impact`, `trace` and `unused` to review a change. The CLI and MCP share result schema v5. MCP clients use the `search` tool with an `action` and optional `params`.
- Follow relationships through routes, components, dependency injection, SQL, GraphQL and Protobuf. Use `search inspect --view flow` to examine parameter, return and field dependencies.
- Recursive analysis shares callee summaries and resumes waiting callers as new effects arrive. Bounded analysis flags incomplete flows. Same-length edits to native macro definitions now invalidate dependent analysis.

## Fresh indexing on 72 projects

On an Apple M1 Max, KodStar finished faster than Graphify 0.9.139 on 54 projects. The median per-project speedup was **1.49×**. Total indexing time was **233.47 s vs. 253.81 s**. KodStar used less peak memory on all 72 projects, with a median reduction of **89.2%**.

Both tools ran once per project. KodStar returned 65 complete and seven partial indexes. The tools cover different relationships, so speed alone does not establish accuracy.

## Before upgrading

Each checkout stores its index and settings in `.kodstar/`. Back up any legacy source checkpoints separately before removing an old installation. Check `complete`, `truncated` and `reasons` before relying on an answer. Use `kodstar manage doctor` to investigate missing inputs.

[Installation and benchmark results](https://github.com/keonho-kim/kodstar/blob/v0.0.0a20270101/README.md) · [CLI and MCP guide](https://github.com/keonho-kim/kodstar/blob/v0.0.0a20270101/docs/integrations.md)
