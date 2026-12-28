# MIT-Tab Rust runtime

`mittab-server` is the Rust HTTP server and operations CLI for MIT-Tab. It uses
Axum and SQLx against the existing MySQL schema and serves the existing Django
templates, webpack bundles, and static assets. During the cutover window, Django
remains in the repository as the parity reference and local fixture loader.

## Local development

Use rustup from the repository root so the toolchain in `rust-toolchain.toml`
matches the one in CI and the runtime image build. Start the Rust runtime with
webpack watching frontend assets.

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
| `MITTAB_STATIC_ROOT` | `staticfiles` | Directory served at `/static/`. Except in development, pages link to its webpack files at `/bundles/<digest>/`, which browsers keep for a year |
| `MITTAB_WEBPACK_STATS` | `webpack-stats.json` | Webpack manifest read for asset tags |
| `MITTAB_SIGNING_KEY` | private Django key if supplied, otherwise random per process | Stable key for native form revisions and notices. Use a separate high-entropy secret of at least 32 bytes per tournament. This key does not enable Django session authentication. |
| `MITTAB_DJANGO_SECRET_KEY` | unset | Optional key for reading legacy Django-signed cookies and invite links during cutover (see Cutover and rollback) |
| `MITTAB_DISABLE_ORIGIN_CACHE` | `0` | Set to `1` to bypass the in-process public page cache |
| `MITTAB_SHARED_PUBLIC_CACHE` | `1` | Emits `Cache-Control: public, max-age=10, s-maxage=10, must-revalidate` and `Vary: Cookie` on anonymous public HTML GET/HEAD 200 responses; set to `0` to send `private, no-store` |
| `MITTAB_PUBLIC_CACHE_REVALIDATE_MS` | `1000` | Bounded in-process freshness window (in ms, `0..=10000`) before a warm public cache entry revalidates its DB revision (key write paths including pairing/release, ballot & e-ballot submission, settings, motions, ranking visibility, outrounds, and backup restore evict immediately; other writes become visible within the revalidation window, and concurrent revalidations and misses are single-flight coalesced) |
| `BACKUP_STORAGE`, `BACKUP_PREFIX`, `BACKUP_BUCKET`, `BACKUP_S3_ENDPOINT`, `AWS_*` | local `mittab/backups` | Use `LOCAL` on durable disk or `S3` with an explicit, tournament-specific prefix, bucket and credentials. Startup checks configuration locally. Verify actual storage access separately. |
| `AWS_SES_*`, `MITTAB_PUBLIC_URL`, `MITTAB_ALLOWED_HOSTS` / `ALLOWED_HOSTS`, `AWS_MAILMANAGER_ADDRESS_LIST` | unset | Outbound SES email configuration (`MITTAB_PUBLIC_URL` sets the canonical link origin; when unset, `MITTAB_ALLOWED_HOSTS` / `ALLOWED_HOSTS` restricts accepted `Host` headers) |
| `SENTRY_DSN`, `SENTRY_ENVIRONMENT`, `SENTRY_RELEASE` (falls back to `MITTAB_SOURCE_REVISION`), `SENTRY_TRACES_SAMPLE_RATE` | unset (`SENTRY_TRACES_SAMPLE_RATE` defaults to `1.0`) | Error, panic, and transaction telemetry (route patterns only; no PII) |
| `TAB_PASSWORD`, `ENTRY_PASSWORD`, `BOARD_PASSWORD` | unset | Initial passwords used by `mittab-server init` |

## Containers and deployment

Set `MITTAB_PUBLIC_URL` to the tournament's HTTPS origin. For email, supply
`AWS_SES_ACCESS_KEY_ID` and `AWS_SES_SECRET_ACCESS_KEY` together, plus
`AWS_SES_SESSION_TOKEN` for temporary credentials. When S3 uses a custom
endpoint such as DigitalOcean Spaces, the mailer never reuses the generic
storage credentials. With standard AWS endpoints the generic AWS credential
pair remains a fallback if both dedicated SES keys are absent.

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

1. Rehearse with a synthetic tournament and an isolated backup location.
   Use the same revision for the web and static components. The standalone
   DigitalOcean template targets `master` after merge. Set both GitHub branch
   fields to the candidate branch for staging. Supply the database cluster,
   database name and user, tab password, signing key, bucket and storage
   credentials through the platform. Keep the signing key consistent across
   replicas and releases so open registration edits survive a restart.
   The template uses the app ID for new backup prefixes. Preserve
   the existing tournament-specific prefix on upgrades so prior backups remain
   reachable. Limit storage credentials to that tournament.
   When a separate deployment service generates the app spec, check its
   runtime variables too. In particular, configure a trusted MySQL CA,
   `MITTAB_SIGNING_KEY`, and the tournament's canonical `MITTAB_PUBLIC_URL`.
   The managed-host certificate bootstrap is for compatibility with existing
   installations and trusts the certificate chain returned at startup.
2. For a Django cutover, finish migrations through `tab.0059_bulkcheckinchange`
   and `registration.0008_registration_schedule_eastern_time`. Stop writes,
   take a private restorable snapshot and retain the previous release. Keep
   database exports outside the checkout, build context and CI artifacts.
3. Start the image. Its entrypoint runs `init` under a database lock and
   preserves existing users and tournament data. Check `/healthz` for HTTP 200.
   The probe returns HTTP 503 if the current round is missing or invalid,
   or if the database fails to respond within two seconds.
   Verify staff sign-in, current pairings, public visibility and static assets.
   Readiness does not test provider permissions. In staging, create, list,
   download and restore a backup, then verify the roster, scratches and
   results. If email is enabled, confirm delivery to a controlled address
   and check that the links point to the intended tournament.
4. Leave `MITTAB_DJANGO_SECRET_KEY` unset unless the tournament used a private
   Django key. Never configure the public default from `mittab/settings.py`.
   Without a private key, staff must sign in again and old Django invite links
   expire. Reissue outstanding invitations as needed.
5. If rollback is needed, stop Rust writes and snapshot the latest state first.
   On a database originally migrated by Django, restart the matching Django
   release with fresh filesystem and shared caches. Check the current round
   and published pages before reopening traffic. Rust `init` maintains the
   `tournament_initialized` marker that prevents Django startup from flushing
   an existing tournament. Rust-only sessions and invitations do not transfer.
   A fresh Rust database lacks Django migration history. Use a validated
   conversion or restore a Django-compatible snapshot before starting Django.
   If direct rollback is required for a new tournament, run Django migrations
   on the empty database before the first Rust `init`.

## Verification

Use a disposable loopback MySQL instance. The parity tests generate their own
data and use temporary local backups and a mock object store. For an optimized
build, add `--release` to the server build and set `MITTAB_PARITY_PROFILE=release`
for pytest.

```bash
cargo fmt --manifest-path rust/Cargo.toml --all --check
cargo clippy --locked --workspace --all-targets --manifest-path rust/Cargo.toml -- -D warnings
cargo test --locked --workspace --all-targets --manifest-path rust/Cargo.toml
DJANGO_SETTINGS_MODULE=mittab.settings uv run --frozen python -m rust.tabulation.compare_with_django
cargo build --locked --manifest-path rust/Cargo.toml -p mittab-server
npm exec -- webpack --config webpack.config.js --mode production
MITTAB_FAKE_WEBPACK_LOADER=1 uv run --frozen pytest rust/server/test_django_parity.py
uv run --frozen python bin/collect-static.py assets staticfiles
MITTAB_FAKE_WEBPACK_LOADER=0 uv run --frozen python -m pytest -p rust.server.browser_tests mittab/libs/tests/web/
```

The last command needs Chrome and ChromeDriver. Django creates the disposable
fixtures and checks the database while Chrome talks to Rust. The browser
tests use a local school directory, temporary backup storage and no outgoing
mail. Omit `-p rust.server.browser_tests` to run the Django reference suite.
