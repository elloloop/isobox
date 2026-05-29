# CLAUDE.md

## How I expect you to write code

**No shortcuts. "Simple" never means "sloppy."** A small diff that hardcodes,
duplicates, or skips a test isn't simpler — it's deferred cost.

1. **Fix causes, not symptoms.** Find the root cause before fixing. If you're
   applying a workaround, say so explicitly and explain why. Never swallow an
   exception or silence an error to make a problem disappear.

2. **Think about consequences.** Before changing shared or widely-used code,
   trace its callers and the invariants they rely on. A fix that's locally
   correct but breaks something elsewhere — now or later — is not a fix.

3. **SOLID, sensibly.** One responsibility per class/widget/function. Separate
   pure logic from I/O so it can be tested. Inject dependencies that cross a
   boundary so they're mockable. Don't add abstractions for things that don't
   cross a boundary.

4. **DRY about knowledge, not appearance.** Don't duplicate a rule or decision.
   Code that merely looks similar but changes for different reasons stays
   separate. When unsure, prefer duplication over a premature/wrong abstraction.

5. **No hardcoded values.** No magic numbers or strings inline — give them
   names. Environment/tenant/feature-specific values go in typed config in
   application code, never scattered literals, never the database.

6. **Readable & maintainable.** Clear names, short flat functions, early
   returns over deep nesting. Comments explain *why*, not *what*. Match the
   existing style of the file you're editing.

7. **Testable, and prove it.** Ship a test for behavior you add or change. If
   something is hard to test, that's a design smell — restructure until it
   isn't. "Works but can't be tested" means it isn't done.

A change is done only when: the cause (not a symptom) is fixed, no new hardcoded
values, a test covers it, and the analyzer/formatter are clean.

## Project facts

> Keep these current as the repo evolves; only write what you've confirmed.

- **Setup command:** `cargo build` (release: `cargo build --release`); requires `protoc` and Docker for code execution
- **Analyze/lint command:** `cargo clippy -- -D warnings`
- **Test command (all):** `cargo test` (or `make test` for unit + e2e + gRPC suites)
- **Test command (single):** `cargo test <name>` (lib only: `cargo test --lib`)
- **Format command:** `cargo fmt` (check: `cargo fmt -- --check`)
- **Run an app:** `cargo run` (or `make dev`); serves HTTP on :8000 and gRPC on :50051
- **Repo layout:** `src/` Rust service (auth/, executor, grpc, questions); `proto/isobox.proto` gRPC contract; `examples/` sample requests + Rust gRPC client; `questions/` test fixtures; `docs/` docs
- **State management / data layer conventions:** Stateless service, no database; configured entirely via environment variables (`AUTH_TYPE`, `API_KEYS`, `JWT_*`, `CORS_*`, `EXECUTION_MODE`, `CONTAINER_RUNTIME`); hash-based dedup cache to skip duplicate executions
- **Generated files NOT to hand-edit:** `src/generated.rs` (tonic-build proto output via `build.rs`); `/target` and `examples/target` build artifacts
- **Other gotchas worth recording:** `protoc` must be installed for the build (CI pins protobuf 25.1); container execution mounts the Docker socket (`/var/run/docker.sock`); CI gates on `cargo clippy -- -D warnings` and `cargo fmt -- --check`; tags `v*` publish multi-arch Docker images to GHCR (and Docker Hub if creds set)
