# dxcore Documentation

Source of truth for dxcore docs.

## Layout

There are two kinds of documentation:

| What | Where | Rendered by |
| --- | --- | --- |
| Narrative guide | `docs/*.mdx` | the Divergex docs site ([Fumadocs](https://fumadocs.dev), repo `divergex/docs`) |
| API reference and crate guide | `crates/core/docs/guides/` plus doc comments | rustdoc |

### The guide

`docs/` holds the guide as MDX files. The Divergex docs site pulls this
directory in at build time (see its `projects.json`).

| File | Purpose |
| --- | --- |
| `meta.json` | Project title and page order; must set `"root": true` |
| `index.mdx` | Landing page |
| `getting-started.mdx`, `exchange.mdx` | Chapters, each with `title` and `description` frontmatter |

This README is not synced; only `.mdx` files and `meta.json` are.

Code in the guide is not written inline. A line inside a code fence such as
`{{#include crates/core/examples/order_book.rs:setup}}` is replaced, at sync
time, with the lines between `ANCHOR: setup` and `ANCHOR_END: setup` in that
file. Paths are relative to the repository root. The guide therefore cannot
drift from the code. When you change an example, keep its `ANCHOR` markers in
step with the chapter that includes it. The publish workflow runs those
examples.

MDX is stricter than Markdown: outside code spans and fences, `{`, `}` and `<`
are parsed as JSX. Put types such as `Vec<T>` in backticks. Diagrams use
` ```mermaid ` fences. Link to other chapters with `./exchange.mdx`, and to the
API reference by path, such as `/api/dxcore/dxcore/trading/index.html`: the
docs site serves the rustdoc doc root at `/api/dxcore/`, so the crate name
comes next. The sync fails on a link to a page that does not exist.

Preview the guide, showing only dxcore and reloading as you edit `docs/` or the
examples:

```bash
scripts/docs.sh preview
```

This runs the docs site from `../docs` (or `$DOCS_SITE_DIR`, or a clone made in
`target/docs-site`) with Node and pnpm. Links to other projects do not resolve
in a single-project preview.

### The API reference

`crates/core/docs/guides/` holds the hand-written markdown guides (inside the
crate so they ship in the published package). The source embeds them
into the rustdoc pages through `include_str!` doc attributes (see
`crates/core/src/lib.rs`). Doctest blocks inside the guides are compiled
and run by `cargo test`, so code examples stay correct. `README.md` is
this index.

The API docs are generated with rustdoc into `target/doc`. Build and view them
locally with:

```bash
scripts/docs.sh serve   # http://localhost:3001/api/dxcore/
```

`scripts/docs.sh api` builds them without serving. `scripts/docs.sh preview`
(see above) shows them inside the docs site.

### Publishing

The workflow `.github/workflows/publish-docs.yml` builds rustdoc, runs the
examples the guide quotes, and uploads the API reference as `api-docs.tar.gz`
on a rolling `api-docs` release of this repository. It runs on pushes to `main`
and on release tags, and stamps rustdoc with the version of the latest `v*` git
tag. With a `DOCS_DISPATCH_TOKEN` secret (write access to `divergex/docs`) it
then triggers a rebuild of the docs site.

The docs site downloads the tarball and serves it at `/api/dxcore/`. It also
syncs the guide from `main` of this repository, so a change to `docs/` or the
examples shows up after its next build.

Test the workflow locally with
`act push -W .github/workflows/publish-docs.yml --job build`; act skips the
publishing steps.

The docs cover only workspace crates (`--no-deps`), so third-party
dependencies are not documented (duh).
