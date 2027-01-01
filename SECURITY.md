# Security

## Reporting

Open a GitHub security advisory on this repository. Please do not file a
public issue for anything that could be exploited.

## Where credentials live

Nothing sensitive belongs inside this repository.

```
~/.kairos/.env          Telegram API credentials, broker server/login
~/.kairos/local.toml    account size, tuned thresholds, source channels
macOS keychain          MT5 password
```

The repository holds `config/default.toml`, which contains only generic
defaults.

Two layers guard against mistakes:

- `.gitignore` covers credential filenames, databases, logs and state
- `.githooks/pre-commit` scans staged content for secret-shaped strings
  and blocks the commit

Enable the hook after cloning:

```bash
git config core.hooksPath .githooks
```

## If you leak a credential

Rewriting history does not un-leak anything. Public repositories are
scraped continuously; assume the value is compromised the moment it is
pushed.

| Leaked | Do this |
|---|---|
| Telegram bot token | `/revoke` in @BotFather |
| Telegram API hash | regenerate at my.telegram.org |
| Telethon session | terminate the session in Telegram → Settings → Devices |
| MT5 password | change it in the broker portal |
| MT5 account number | not secret alone, but rotate the password |

A Telethon session string is the most serious of these. It grants read
access to every chat in the account without a password or 2FA prompt.

## Threat model

This software holds broker credentials and can place orders. Anyone with
write access to the machine running it can move money.

- run it under your own user account, not as root
- `chmod 600 ~/.kairos/.env`
- keep `DEMO_ONLY=true` until you have your own evidence
- Redis binds to localhost by default — do not expose it
- review dependency updates; this process can place trades
