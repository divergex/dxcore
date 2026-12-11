#!/usr/bin/env bash
# Run the API docs workflow locally with act. The job runs in an image with a
# Rust toolchain (scripts/act/Dockerfile), and cargo's registry and target/ live
# in docker volumes, so reruns are incremental. act skips the publishing steps
# (it sets ACT). Needs docker and act.
#
# Usage: scripts/act.sh [extra act args]
set -euo pipefail

cd "$(dirname "$0")/.."

image=dxcore-act
docker build -q -t "$image" scripts/act >/dev/null

exec act workflow_dispatch \
  -W .github/workflows/publish-docs.yml \
  --job build \
  -P "ubuntu-latest=$image" \
  --pull=false \
  --container-options "-v dxcore-act-cargo:/usr/local/cargo/registry -v dxcore-act-target:$PWD/target" \
  "$@"
