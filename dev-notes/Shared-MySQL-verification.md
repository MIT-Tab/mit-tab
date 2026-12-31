# Shared MySQL backups: verification

Internal notes moved out of the public `docs/Shared-MySQL.md`.

The deployed server implements the shared-cluster dump and restore flags in
`rust/server/src/backups/mod.rs`. Its HTTP test is
`test_native_shared_mysql_restricted_tenant_backup_and_restore` in
`rust/server/test_django_parity.py`. The Django tests named below exercise the
reference implementation under `mittab/`.

The six unit cases cover default legacy behavior, snapshot flags, MariaDB
compatibility, scratch exclusions, subprocess credential handling and rollback.
The opt-in integration case creates two disposable schemas/users with restricted
schema grants, runs real Django migrations/initialization, submits registrations,
then dumps/restores and recovers from invalid SQL. It also proves that peer reads,
peer deletion and global locks are denied while the other tenant remains intact.

On a **private disposable** MySQL 8 server, configure the normal test DB connection
as an administrator permitted to create/drop users and databases, then run:

```bash
MITTAB_TEST_SHARED_MYSQL=1 .agents/skills/mittab-task/scripts/mt-test \
  mittab/libs/tests/test_shared_mysql_backups.py \
  mittab/libs/tests/test_shared_mysql_integration.py
```

CI enables that integration test against its disposable MySQL service. The test
was also run locally with MariaDB 10.11 CLI tools against MySQL 8.0.43, matching
the production image's default-mysql-client family. Managed DigitalOcean user
restrictions, App Platform database binding and simultaneous tournament load
still require the canary described in the deployer PR before shared hosting is
enabled for paid bookings. This backup change alone moves no database.
