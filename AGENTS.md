# agora-trading-api Codex Guidance

This repository is production-sensitive and owns the split Trading runtime.
The service is the Rust workspace in `rust/`, run in production by systemd
(`scripts/rust/ops/`). The Java implementation was removed; its last commit is
`cc8141220c4ccdabcf1d8f3bb0714ba4b4700da5`.

- Operate, update and roll back with `docs/deploy-runbook.md`.
- Never start the retained Java jar or remove `.rust-active` on the server while
  Rust is enabled: both would order with the same OKX key.

Read these files before non-trivial analysis or edits:

- `SERVICE_BOUNDARY.md` for service ownership and cross-service dependency
  rules.
- `docs/strategy-driven-minimal-runtime.md` for the active strategy-first
  runtime contract.
- `docs/behavior-differences-from-java.md` for inherited limitations.
- `docs/deploy-runbook.md` for deployment, authorized limits and incidents.

Default workflow:

1. Start with `git status --short --branch`.
2. Classify production, trading strategy, OCO/grid, order, fund, Earn, MCP
   write, scheduler, and database risk before editing.
3. Keep unrelated local or server-side changes intact.
4. For code changes, in `rust/`: `cargo fmt --all -- --check`,
   `cargo clippy --locked --workspace --all-targets`, and
   `cargo test --locked --workspace`. Database scenario tests are ignored by
   default; run them with `-- --include-ignored` and `AGORA_TEST_MYSQL` pointing
   at a local throwaway MySQL (see README).
5. For script changes, run `bash -n` on the changed script.
6. For docs-only changes, `git diff --check` is normally enough.
7. Deploy only when runtime behavior changed and the requested scope permits it.

Standing boundaries:

- Do not import AgoraMarketAPI marketplace entities, repositories, controllers,
  or service implementations.
- Keep marketplace access behind explicit internal-client SDK or HTTP DTO
  contracts. The service currently calls no marketplace API.
- Do not add shared marketplace login/user/profile dependencies unless a future
  product requirement explicitly authorizes a DTO-only design.
- Do not run DB migrations, baseline regeneration, extra-table cleanup, or table
  drops unless explicitly authorized for the shared-DB split state.
- Pause before live strategy, OCO/grid, order, fund, Earn, scheduler enablement,
  Telegram-send, external-backfill/import, or production mutation changes unless
  explicitly authorized.
- Treat extra marketplace/shared tables in `agora_market` as expected while DB
  remains shared; do not clean them up from this service.
