#!/usr/bin/env bash
set -euo pipefail
lscpu | grep -E '^(Model name|CPU\(s\)):'
free -h
sudo apt-get update -qq
sudo apt-get install --no-install-recommends -y -qq fonts-noto-core fonts-noto-cjk \
  libwayland-dev libxkbcommon-dev
git worktree add --detach "$RUNNER_TEMP/base" "$BASE_SHA"
git worktree add --detach "$RUNNER_TEMP/head" "$HEAD_SHA"
(cd "$RUNNER_TEMP/head" && rustup show)
