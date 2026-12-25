#!/usr/bin/env bash
# Hosted Linux CLI and coverage runners usually already have OpenSSL development tools.
set -euo pipefail

updated=false
install_missing() {
  if [[ $updated == false ]]; then
    sudo apt-get update
    updated=true
  fi
  sudo apt-get install -y "$@"
}

openssl_ready() {
  pkg-config --exists openssl &&
    printf '#include <openssl/ssl.h>\n' | cc -E -x c - >/dev/null
}

if ! command -v pkg-config >/dev/null; then
  install_missing pkg-config
fi
if ! openssl_ready 2>/dev/null; then
  install_missing libssl-dev
fi
openssl_ready
