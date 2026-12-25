# Backups on shared MySQL

`MYSQL_SHARED_CLUSTER=true` enables backups/restores for a restricted user with
DDL/DML privileges on exactly one InnoDB schema. It defaults to false, so existing
standalone deployments retain their existing backup commands and lock behavior.
The companion mittab-deploy shared-hosting release supplies the flag only to new
shared tenants; do not enable it on live tournaments as part of this rollout.

Shared dumps use `--single-transaction --skip-lock-tables --skip-add-locks
--no-tablespaces`. MySQL clients additionally receive `--set-gtid-purged=OFF`;
MariaDB clients are detected via `mysqldump --help` and omit that unsupported flag.
New dumps contain no table LOCK statements. The deployer also grants schema-only
LOCK TABLES so older standalone tournament dumps remain importable; global locks
remain forbidden. Passwords use the child process's MYSQL_PWD environment,
not command arguments or subprocess exception arguments. This does not isolate
credentials from other processes running as the same operating-system user.

A failed restore still attempts to restore the pre-upload snapshot, as before.
Snapshot consistency assumes all tournament tables are InnoDB and no schema
migration runs concurrently. Restore can still disrupt requests in that tenant;
it does not acquire a global cluster lock. No cross-tenant privileges are needed.

## Verification

`test_native_shared_mysql_restricted_tenant_backup_and_restore` in
`rust/server/test_django_parity.py` creates a tenant whose user can reach one
schema and open four connections. It starts the Rust server with
`MYSQL_SHARED_CLUSTER=true`, takes a backup, adds a school and restores. The dump
must hold no `LOCK TABLES`, and only the backed-up school may remain. CI runs it
against its disposable MySQL service.

Managed DigitalOcean user restrictions, App Platform database binding and
simultaneous tournament load still require the canary described in the deployer
PR before shared hosting is enabled for paid bookings.
