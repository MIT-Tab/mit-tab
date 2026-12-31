# Board access: verification

Internal notes moved out of the public `docs/Board-Access.md`.

The deployed board boundary is the Rust allowlist in `rust/server/src/auth/access.rs`
(`BOARD_PUBLIC_GET_ROUTES`, `board_public_route_allowed` and its unit test). The
Rust HTTP tests are the `test_*board*` cases in `rust/server/test_django_parity.py`,
for example `test_board_denial_flash_matches_django_and_is_session_bound` and
`test_native_board_bracket_operations_allow_only_team_room_and_result_fields`.
The Django suite named below tests the reference implementation under `mittab/`,
which the parity tests compare against.

`mittab/libs/tests/views/test_board_audit_access.py` tests access timing, active
sessions, extra privilege flags, direct protected-route requests, response
projection, independence from scratch/calibration changes, prohibited database
reads, read-only inrounds, protected-state preservation, judge-logic isolation,
bracket/seed correctness, stale forms, CSRF and transaction rollback.

Run this suite together with the existing board, tab, export, public-view and
outround tests. The required lint commands remain those in AGENTS.md. Core feature
changes require no dependency updates or database migration.

The security suite has been exercised on isolated SQLite and MySQL 8.0.43,
including direct-access attempts with additional staff and superuser privileges.
External backup subprocesses were stubbed during these local runs to avoid
contacting another tournament database. No dependency versions were changed.
