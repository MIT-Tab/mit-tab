# MIT-Tab Rust runtime

`mittab-server` is the Rust HTTP server and operations CLI for MIT-Tab. It uses
Axum and SQLx against the existing MySQL schema and serves the existing Django
templates, webpack bundles, and static assets. During the cutover window, Django
remains in the repository as the parity reference and local fixture loader.

## Local development

Start the Rust runtime with webpack watching frontend assets:

```bash
./bin/dev-server
```

Or use the worktree-isolated agent launcher (defaults to Rust; pass `--django`
to start Django's `runserver` for side-by-side comparison):

```bash
scripts=.agents/skills/mittab-task/scripts
"$scripts/dev-up"
"$scripts/dev-down"
"$scripts/dev-up" --django
```

Restart the server after changing Rust code or compiled templates.

## CLI subcommands

`mittab-server` supports:

- `mittab-server serve` (default): run the HTTP server.
- `mittab-server migrate`: create missing tables and apply schema checks without
  initializing tournament accounts/settings.
- `mittab-server init`: prepare the schema and ensure the tournament, settings,
  and default accounts (`tab`, `entry`) are initialized.
- `mittab-server simulate-rounds`: populate simulated round outcomes (non-production).
- `mittab-server export-stats [args]`: export tournament statistics.
- `mittab-server load-test [args]`: generate fixture load data (non-production).
- `mittab-server --version` (`-V`): print the server version.

## Configuration

| Variable | Default | Purpose |
| --- | --- | --- |
| `MITTAB_RUST_LISTEN` | `127.0.0.1:8000` (`0.0.0.0:${PORT:-8000}` in `bin/start-server.sh`) | Bind address for HTTP traffic |
| `MYSQL_HOST`, `MYSQL_PORT`, `MYSQL_DATABASE`, `MYSQL_USER`, `MYSQL_PASSWORD` | `127.0.0.1`, `3306`, `mittab`, `root`, empty | MySQL connection parameters |
| `MYSQL_SSL_CA` / `MYSQL_CA_CERT` / `MYSQL_SSL_FILENAME` | `tmp/digitalocean-db-ca.pem` | TLS CA bundle required for non-loopback MySQL hosts (`VerifyIdentity`). `bin/start-server.sh` materializes `MYSQL_CA_CERT` or bootstraps managed `*.db.ondigitalocean.com` CAs when no explicit CA is configured. |
| `MITTAB_STATIC_ROOT` | `staticfiles` | Directory served at `/static/` |
| `MITTAB_WEBPACK_STATS` | `webpack-stats.json` | Webpack manifest read for asset tags |
| `MITTAB_DJANGO_SECRET_KEY` | unset | Enables reading existing Django-signed cookies/sessions and staff invite links during cutover |
| `MITTAB_DISABLE_ORIGIN_CACHE` | `0` | Set to `1` to bypass the in-process public page cache |
| `MITTAB_SHARED_PUBLIC_CACHE` | `1` | Emits `Cache-Control: public, max-age=10, s-maxage=10, must-revalidate` and `Vary: Cookie` on anonymous public HTML GET/HEAD 200 responses; set to `0` to send `private, no-store` |
| `BACKUP_STORAGE`, `BACKUP_PREFIX`, `BACKUP_BUCKET`, `BACKUP_S3_ENDPOINT`, `AWS_*` | local `mittab/backups` | Local or S3-compatible backup storage |
| `AWS_SES_*`, `MITTAB_PUBLIC_URL`, `AWS_MAILMANAGER_ADDRESS_LIST` | unset | Outbound SES email configuration |
| `SENTRY_DSN`, `SENTRY_ENVIRONMENT`, `SENTRY_RELEASE`, `SENTRY_TRACES_SAMPLE_RATE` | unset | Error and transaction telemetry (route patterns only; no PII) |
| `TAB_PASSWORD`, `ENTRY_PASSWORD` | unset | Initial passwords used by `mittab-server init` |

## Containers and deployment

- `Dockerfile` builds frontend assets (Node 22), collects static files
  (including Django admin assets), compiles `mittab-server --release --locked`,
  and packages a minimal `debian:trixie-slim` runtime image without Python or
  Node. `bin/start-server.sh` prepares MySQL TLS, runs `mittab-server init`, and
  execs `mittab-server serve`.
- `Dockerfile.static` exports the identical static bundle for DigitalOcean App
  Platform's static site component declared in `.do/deploy.template.yaml`.

## Post-quantum transport

At startup `mittab-server` installs the `rustls` AWS-LC provider with
`prefer-post-quantum`, preferring hybrid `X25519MLKEM768` (with classical
`X25519` fallback) for outbound TLS connections across SQLx (MySQL), `reqwest`
(AWS S3/SES and external HTTP calls), and Sentry (`ureq` with `rustls`). The
runtime container image also pins OpenSSL 3.5+ (`debian:trixie-slim`) for
`mariadb-client` / `openssl` tooling.

## Cutover and rollback

- **Adopting an existing Django database**: Point `mittab-server` at the
  existing MySQL database and set `MITTAB_DJANGO_SECRET_KEY` to Django's
  `SECRET_KEY` so existing signed sessions, CSRF cookies, and staff invitation
  tokens continue to work seamlessly across cutover.
- **Rollback**: A database originally created and migrated by Django can be
  rolled back to Django directly. A fresh database initialized solely by
  `mittab-server init` does not populate Django's `django_migrations` history
  table, so moving a Rust-initialized tournament back to Django requires a
  validated migration-history conversion or restoring a Django-compatible backup.

## Verification

```bash
cargo fmt --manifest-path rust/Cargo.toml --all --check
cargo clippy --locked --workspace --all-targets --manifest-path rust/Cargo.toml -- -D warnings
cargo test --locked --workspace --all-targets --manifest-path rust/Cargo.toml
DJANGO_SETTINGS_MODULE=mittab.settings uv run --frozen python -m rust.tabulation.compare_with_django
cargo build --locked --manifest-path rust/Cargo.toml -p mittab-server
MITTAB_FAKE_WEBPACK_LOADER=1 uv run --frozen pytest rust/server/test_django_parity.py
```
