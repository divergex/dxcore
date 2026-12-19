#!/usr/bin/env bash
# Documentation tasks for dxcore.
#
# Usage: scripts/docs.sh <command> [port]
#   api            build the rustdoc API reference into target/site/api,
#                  stamped with the latest tag as CI does
#   serve [port]   build the API reference and serve target/site (default 3001)
#   preview [port] preview the guides in the Divergex docs site, showing only
#                  dxcore: builds the API reference and serves it with the
#                  guides at /api/dxcore/, and reloads as docs/ and the
#                  examples change (default 3000)
#
# preview needs Node and pnpm. It uses the docs site checkout at ../docs, or
# $DOCS_SITE_DIR, or clones $DOCS_SITE_REPO into target/docs-site.
set -euo pipefail

cd "$(dirname "$0")/.."
repo="$PWD"

api() {
  local tag
  tag="$(git describe --tags --abbrev=0 --match 'v[0-9]*' 2>/dev/null || true)"
  if [[ -z "$tag" ]]; then
    tag="$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)"
  fi
  CARGO_TARGET_DIR=target RUSTDOCFLAGS="--crate-version $tag" cargo doc --no-deps --workspace --features dxcore/strategies
  rm -rf target/site
  mkdir -p target/site
  cp -r target/doc target/site/api
  echo "API reference in target/site/api"
}

site_dir() {
  if [[ -n "${DOCS_SITE_DIR:-}" ]]; then
    realpath "$DOCS_SITE_DIR"
  elif [[ -f ../docs/projects.json ]]; then
    realpath ../docs
  else
    local dir=target/docs-site
    if [[ -d "$dir" ]]; then
      git -C "$dir" pull --ff-only >&2
    else
      git clone --depth 1 "${DOCS_SITE_REPO:-https://github.com/divergex/docs.git}" "$dir" >&2
    fi
    realpath "$dir"
  fi
}

preview() {
  local port="${1:-3000}" site
  site="$(site_dir)"
  (cd "$site" && pnpm install --frozen-lockfile)

  # The site serves the API reference itself, at /api/dxcore/.
  api

  local sync=(node "$site/scripts/sync-docs.mjs" --local "dxcore=$repo" --only dxcore)
  "${sync[@]}" --api
  "${sync[@]}" --watch &
  trap 'kill $! 2>/dev/null || true' EXIT

  cd "$site"
  pnpm dev -p "$port"
}

case "${1:-}" in
  api) api ;;
  serve)
    api
    echo "http://localhost:${2:-3001}/api/dxcore/"
    exec python3 -m http.server "${2:-3001}" -d target/site
    ;;
  preview) preview "${2:-3000}" ;;
  *)
    echo "usage: $0 api | serve [port] | preview [port]" >&2
    exit 2
    ;;
esac
