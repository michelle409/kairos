# Configuration

Two layers. One is public, one never leaves your machine.

```
kairos/config/default.toml     ← this repo, public, committed
~/.kairos/local.toml           ← your machine only, never committed
~/.kairos/.env                 ← credentials, never committed
```

`local.toml` is merged over `default.toml` at startup. Anything you set there
wins. Anything you omit falls back to the default.

---

## Why secrets live outside the repo

Not in `kairos/.env` with a gitignore rule — **outside the repo directory
entirely**, in `~/.kairos/`.

A gitignore rule is a request. `git add -f`, a misconfigured editor, a
`git stash -u` gone wrong, or a tool that writes to the wrong path can all
get around it. A file that isn't in the working tree cannot be committed by
any of those paths.

This matters more on a public repo. A leaked Telegram session string gives
someone full read access to every chat in your account, and GitHub's secret
scanner does not recognise that format.

---

## First-time setup

```bash
mkdir -p ~/.kairos
cp config/env.example ~/.kairos/.env
cp config/local.example.toml ~/.kairos/local.toml
chmod 600 ~/.kairos/.env
```

Fill in `~/.kairos/.env`. The MT5 password is not in that file — it is stored
in the macOS keychain on first run.

---

## What belongs where

| Setting | `default.toml` (public) | `local.toml` (private) |
|---|---|---|
| Detector parameters | yes | override while tuning |
| Session windows | yes | — |
| Generic risk defaults | yes | — |
| Your account size | — | yes |
| Your risk appetite | — | yes |
| Tuned scoring weights | placeholder only | yes |
| Searched thresholds | placeholder only | yes |
| Telegram source channels | — | yes |
| Broker / login | — | yes |

The weights and thresholds in `default.toml` are deliberately placeholders.
Whatever you arrive at after running the threshold search is specific to your
signal sources and your account — keep it in `local.toml`.

---

## Environment override

Any key can be overridden by an env var, uppercased with `__` for nesting:

```
KAIROS__RISK__BASE_PCT=0.005
KAIROS__EXECUTION__DRY_RUN=false
```

Useful for CI and for one-off runs without editing files.

---

## Precedence

```
env vars  >  ~/.kairos/local.toml  >  config/default.toml
```

At startup the resolved config is validated and printed with secrets masked.
If something is wrong it fails there, not mid-trade.

---

## Python version

PyO3 supports a bounded range of CPython versions, and `pyo3-ffi` probes
whichever interpreter is on `PATH` when the Rust core is built. A newer
Python than PyO3 supports fails the build outright:

```
error: the configured Python interpreter version (3.14) is newer than
       PyO3's maximum supported version (3.13)
```

CI pins 3.11 for this reason. Locally, build inside the project venv so the
same interpreter is found. If you upgrade Python past PyO3's ceiling, bump
`pyo3` in the workspace `Cargo.toml` first.
