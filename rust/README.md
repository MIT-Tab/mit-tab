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
  and default accounts (`tab`, `entry`, `board`) are initialized.
- `mittab-server simulate-rounds`: populate simulated round outcomes (non-production).
- `mittab-server export-stats [args]`: export tournament statistics.
- `mittab-server load-test [args]`: generate fixture load data (non-production).
- `mittab-server --version` (`-V`): print the server version.

## Configuration

| Variable | Default | Purpose |
| --- | --- | --- |
| `MITTAB_RUST_LISTEN` | `127.0.0.1:8000` (`0.0.0.0:${PORT:-8000}` in `bin/start-server.sh`) | Bind address for HTTP traffic |
| `MYSQL_HOST`, `MYSQL_PORT`, `MYSQL_DATABASE`, `MYSQL_USER`, `MYSQL_PASSWORD` | `127.0.0.1`, `3306`, `mittab`, `root`, empty | MySQL connection parameters |
| `MYSQL_SHARED_CLUSTER` | `false` | Enables shared-MySQL pool bounds: defaults `MITTAB_DATABASE_POOL_SIZE` to `GUNICORN_WORKERS * GUNICORN_CONNECTIONS` (or `2` if unset, leaving 2 connections free for backup/restore), acquire timeout to `10s`, and idle timeout to `30s` |
| `MITTAB_DATABASE_POOL_SIZE` | `10` (standalone) or shared-cluster budget | Explicit MySQL connection pool size (`1..=64`) |
| `MITTAB_DATABASE_ACQUIRE_TIMEOUT_SECONDS` | `5` (standalone) / `10` (shared) | MySQL pool connection acquire timeout (`1..=300`) |
| `MITTAB_DATABASE_IDLE_TIMEOUT_SECONDS` | SQLx default (standalone) / `30` (shared) | Idle MySQL connection eviction timeout (`1..=3600`) |
| `MYSQL_SSL_CA` / `MYSQL_CA_CERT` / `MYSQL_SSL_FILENAME` | `tmp/digitalocean-db-ca.pem` | TLS CA bundle required for non-loopback MySQL hosts (`VerifyIdentity`). `bin/start-server.sh` materializes `MYSQL_CA_CERT` or bootstraps managed `*.db.ondigitalocean.com` CAs when no explicit CA is configured. |
| `MITTAB_STATIC_ROOT` | `staticfiles` | Directory served at `/static/` |
| `MITTAB_WEBPACK_STATS` | `webpack-stats.json` | Webpack manifest read for asset tags |
| `MITTAB_DJANGO_SECRET_KEY` | unset | Optional key for reading legacy Django-signed cookies and invite links during cutover (see Cutover and rollback) |
| `MITTAB_DISABLE_ORIGIN_CACHE` | `0` | Set to `1` to bypass the in-process public page cache |
| `MITTAB_SHARED_PUBLIC_CACHE` | `1` | Emits `Cache-Control: public, max-age=10, s-maxage=10, must-revalidate` and `Vary: Cookie` on anonymous public HTML GET/HEAD 200 responses; set to `0` to send `private, no-store` |
| `MITTAB_PUBLIC_CACHE_REVALIDATE_MS` | `1000` | Bounded in-process freshness window (in ms, `0..=10000`) before a warm public cache entry revalidates its DB revision (key write paths including pairing/release, ballot & e-ballot submission, settings, motions, ranking visibility, outrounds, and backup restore evict immediately; other writes become visible within the revalidation window, and concurrent revalidations and misses are single-flight coalesced) |
| `BACKUP_STORAGE`, `BACKUP_PREFIX`, `BACKUP_BUCKET`, `BACKUP_S3_ENDPOINT`, `AWS_*` | local `mittab/backups` | Local or S3-compatible backup storage |
| `AWS_SES_*`, `MITTAB_PUBLIC_URL`, `MITTAB_ALLOWED_HOSTS` / `ALLOWED_HOSTS`, `AWS_MAILMANAGER_ADDRESS_LIST` | unset | Outbound SES email configuration (`MITTAB_PUBLIC_URL` sets the canonical link origin; when unset, `MITTAB_ALLOWED_HOSTS` / `ALLOWED_HOSTS` restricts accepted `Host` headers) |
| `SENTRY_DSN`, `SENTRY_ENVIRONMENT`, `SENTRY_RELEASE` (falls back to `MITTAB_SOURCE_REVISION`), `SENTRY_TRACES_SAMPLE_RATE` | unset (`SENTRY_TRACES_SAMPLE_RATE` defaults to `1.0`) | Error, panic, and transaction telemetry (route patterns only; no PII) |
| `TAB_PASSWORD`, `ENTRY_PASSWORD`, `BOARD_PASSWORD` | unset | Initial passwords used by `mittab-server init` |

## Containers and deployment

- `Dockerfile` builds frontend assets (Node 22), collects static files
  (including Django admin assets), compiles `mittab-server --release --locked`,
  and packages a minimal `debian:trixie-slim` runtime image without Python or
  Node. `bin/start-server.sh` prepares MySQL TLS, runs `mittab-server init`, and
  execs `mittab-server serve`.
- `Dockerfile.static` exports the identical static bundle for DigitalOcean App
  Platform's static site component declared in `.do/deploy.template.yaml`.

## Workspace architecture

- `rust/tabulation/` (`mittab-tabulation`): pure, dependency-free tabulation algorithms (blossom matching, prelim pairing, judge/room/outround assignment, standings, scoring, brackets, and CPython-compatible deterministic PRNG).
- `rust/server/` (`mittab-server`): Axum + SQLx HTTP server and CLI, organized by domain:
  - `src/main.rs`, `src/config.rs`, `src/domain.rs`: CLI entry point, env/pool config, and shared domain types (`Victor`, `Division`, `setting_key`).
  - `src/http/`: `App` state, Axum router (`router.rs`), single-flight/coalesced public cache (`cache.rs`), response helpers & structured error logging (`support.rs`).
  - `src/auth/`: access policy & single-source-of-truth board route allowlist (`access.rs`), login/CSRF/bounded PBKDF2 (`login.rs`, `passwords.rs`), native & Django sessions.
  - `src/db/`: canonical row-lock ordering (`locks.rs`), schema setup (`schema.rs`), settings, tournament snapshot loader, entity helpers, audit trails.
  - `src/public/`, `src/staff/`, `src/board/`, `src/registration/`, `src/portals/`, `src/admin/`: feature handlers grouped by user role and workflow.
  - `src/backups/`, `src/email/`, `src/render/`, `src/cli/`, `src/integrations/`: backup dump/restore, SES email delivery, template rendering, CLI tools, AWS SigV4 HTTP, bounded Sentry telemetry, and streaming-preflighted spreadsheet I/O.

## Post-quantum transport

At startup `mittab-server` installs the `rustls` AWS-LC provider with
`prefer-post-quantum`, preferring hybrid `X25519MLKEM768` (with classical
`X25519` fallback) for outbound TLS connections across SQLx (MySQL), `reqwest`
(AWS S3/SES and external HTTP calls), and Sentry (`reqwest` transport with
explicit 5s connect / 10s total timeouts). All application cryptography (PBKDF2,
HMAC, SHA-256, CSPRNG) is unified on `aws-lc-rs`. The runtime container image
also pins OpenSSL 3.5+ (`debian:trixie-slim`) for `mariadb-client` / `openssl`
tooling.

## Cutover and rollback

- **Adopting an existing Django database**: Point `mittab-server` at the
  existing MySQL database. Leave `MITTAB_DJANGO_SECRET_KEY` unset unless the
  existing tournament deployed a private per-tournament Django `SECRET_KEY`;
  do not configure the public default key checked into `mittab/settings.py`.
  Leaving `MITTAB_DJANGO_SECRET_KEY` unset requires signed-in staff to sign in
  again once after cutover and invalidates pre-cutover Django invite links.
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
