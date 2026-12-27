#!/usr/bin/env bash
set -euo pipefail
lscpu | grep -E '^(Model name|CPU\(s\)|Thread\(s\) per core):'
free -h
sudo apt-get update -qq
sudo apt-get install --no-install-recommends -y -qq fonts-noto-core fonts-noto-cjk \
  libwayland-dev libxkbcommon-dev
