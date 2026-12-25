- Environment uses `uv`. Run Python commands with `uv run ...` and install dependencies with `uv sync --all-groups`.
- Before handing off changes, run `cargo fmt --manifest-path rust/Cargo.toml --all --check`, `cargo clippy --locked --workspace --all-targets --manifest-path rust/Cargo.toml -- -D warnings`, `cargo test --locked --workspace --all-targets --manifest-path rust/Cargo.toml`, `uv run python bin/check-dependency-age`, `uv run pylint mittab`, and `npm run lint`. CI's lint job runs the same Rust checks on the deployed server code.
- Dependency updates and additions must choose direct Python, NPM and Rust crate dependency versions released at least 30 days ago and no more than 913 days ago. The dependency age check runs as its own lint-step check, blocks new or changed direct dependency versions outside that window, and leaves pre-existing out-of-window versions as warnings.
- Read failing CI with `gh pr list -R MIT-Tab/mit-tab --json number,title,statusCheckRollup` and CircleCI build logs from the failing `targetUrl`, e.g. `curl -fsSL https://circleci.com/api/v1.1/project/github/MIT-Tab/mit-tab/<build_num>`.
- For every implementation task, read and follow `.agents/skills/mittab-task/SKILL.md` before changing files. Use this repo copy even if an older user-level `mittab-task` skill is installed.
- When the user starts a chat by asking you to implement a feature or fix a bug, treat that request as authorization to push a branch and open a pull request. Open the PR as part of the task unless the user asks to keep the work local or says otherwise.
- Never manually poll CI. Use the skill's CI watcher once, with the agent's background completion mechanism, then end the turn. See the skill for Codex and Claude instructions.
- `docs/` is public-facing guidance for using the platform during a tournament. Add documentation there only when tournament directors need to understand a feature or take action. Keep internal architecture, storage design, verification, and migration details in PR descriptions or `dev-notes/`. Automatic fixes that require no action from tournament directors do not need public documentation.

## Board access invariants

- Board access opens at the chronological end of inrounds: once outrounds exist, or at least 80% of final-inround outcomes are entered. Do not require complete ballot/score data, and do not open access merely because the final round was paired.
- Board must never receive additional scratch or judge-calibration information beyond public pairings. Actual assigned judge identities, public chair roles, and structured manual assignment history are allowed. Scratch existence/counts/history, judge eligibility lists, conflict reasons, judge ranks, wing-only flags and calibration-derived ordering are forbidden in responses, errors, exports, audit records, and alternate entrypoints.
- Inround pairings and results are read-only for board. Only outround teams/sides/rooms/outcomes/choice, judge is_dino, and the existing APDA IDs/publication controls may be edited.
- Board must not access Django admin, backups (including scratch-free backups), raw archives, profiler/debug tools, team portals, or judge-code portals.
- Board outround commands may operate on teams, sides, rooms, and results only. They must never call judge pairing/eligibility logic or alter/delete existing judge assignments or chairs, including indirectly through round deletion.
- Use explicit server-side route/method and field allowlists. Broader staff permissions must not override board restrictions. Do not pass unrestricted Judge, Scratch, or AuditEvent objects to board templates or serializers.
- Access expansions must include negative authorization tests, response-schema tests, tests that changing protected data cannot change board responses for otherwise identical allowed state, and tests that board mutations leave protected state unchanged.
- The implemented behavior and security boundary are documented in [docs/Board-Access.md](docs/Board-Access.md); how it is tested is in [dev-notes/Board-Access-verification.md](dev-notes/Board-Access-verification.md).

## User-facing copy

- Implementation instructions describe how to build a feature; they are not copy
  that must appear on the feature's page. Display text only when it helps the user
  understand or use the product, not as evidence that a request was implemented.
- For example, the board audit request called for read-only pairings and recorded
  manual edits. Do not turn those implementation requirements into a banner such
  as "Pairings and outcomes are read-only. Manual edits show the recorded changes;
  older actions may have no recorded history." Show the pairings, manual edits,
  and useful controls directly instead.
