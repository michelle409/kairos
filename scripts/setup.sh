#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."

echo "==> prerequisites"
command -v python3 >/dev/null || { echo "python3 missing"; exit 1; }
command -v cargo   >/dev/null || { echo "rust missing — https://rustup.rs"; exit 1; }
command -v redis-server >/dev/null || { echo "redis missing — brew install redis"; exit 1; }

echo "==> secret-scanning hook"
git config core.hooksPath .githooks
chmod +x .githooks/pre-commit

echo "==> redis"
brew services start redis 2>/dev/null || echo "   (already running, or not brew-managed)"

echo "==> python env"
[ -d .venv ] || python3 -m venv .venv
source .venv/bin/activate
pip install -q --upgrade pip
pip install -q -r requirements-dev.txt

echo "==> chromium"
playwright install chromium

echo "==> rust core"
cargo build --release
maturin develop --release

echo "==> local config (outside the repo)"
mkdir -p ~/.kairos
if [ ! -f ~/.kairos/.env ]; then
    cp config/env.example ~/.kairos/.env
    chmod 600 ~/.kairos/.env
    echo "   created ~/.kairos/.env — fill it in"
else
    echo "   ~/.kairos/.env exists, untouched"
fi
if [ ! -f ~/.kairos/local.toml ]; then
    cp config/local.example.toml ~/.kairos/local.toml
    echo "   created ~/.kairos/local.toml"
else
    echo "   ~/.kairos/local.toml exists, untouched"
fi

echo
echo "done. next:"
echo "  1. edit ~/.kairos/.env"
echo "  2. python -m kairos --dry-run"
