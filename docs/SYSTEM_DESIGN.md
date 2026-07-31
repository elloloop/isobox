# IsoBox — System Design & Onboarding

> A ground-truth engineering document: every claim below is verified against the code and
> cited as `file:line`. All diagrams are constructed **exclusively from the source**
> (route registrations, type definitions, traced call chains) — not from the repo's own
> README/architecture docs, which are used only as a comparison baseline. Where the
> README and the code disagree, the code wins and the mismatch is recorded in
> [§9 Docs vs. code drift](#9-docs-vs-code-drift--sharp-edges).

---

## 1. What is this?

IsoBox is a **remote code execution service**: clients POST source code (optionally with
test cases), IsoBox runs it inside a fresh, locked-down, network-less Docker container,
and returns stdout/stderr/exit-code (plus per-test-case pass/fail verdicts). It is the
"run button" backend for an online IDE, coding-education platform, or online judge —
the same product category as Judge0 or Piston.

It is a single stateless Rust binary (Actix-Web + Tonic) exposing the same capability
over **HTTP REST (port 8000)** and **gRPC (port 50051 by default)**, with no database:
all state lives in the request, all configuration in environment variables.

**Who uses it:** platform engineers embedding code execution into their product (the
API consumer), and operators deploying it (Docker Compose / GHCR image).

---

## 2. User journeys

### J1 — "Run my snippet" (online IDE)
An end user of some coding platform hits *Run*. The platform backend:
1. Calls `POST /api/v1/execute` with `{language, code}` and an API key.
2. IsoBox spins up a one-shot container for that language, executes, tears down.
3. Platform renders `stdout`, `stderr`, `exit_code`, `time_taken` to the user.

Touches: [`execute_code`](../src/main.rs#L232) → [`CodeExecutor::execute`](../src/executor.rs#L862).

### J2 — "Grade my submission" (online judge / education)
A student submits a solution; the platform grades it against N test cases:
1. Calls `POST /api/v1/execute/test-cases` with `{language, code, test_cases[]}` where
   each test case has `input` (piped to stdin), optional `expected_output`, and optional
   per-case `timeout_seconds` / `memory_limit_mb`.
2. IsoBox compiles once (if needed), then runs the program once **per test case**,
   piping the case's input to stdin.
3. Response contains `test_results[]` with `passed`, `actual_output`, and an
   `error_message` like `Expected: '6', Got: '5'`.

Variants: `POST /api/v1/execute/test-files` (inputs inline as named files,
[main.rs:309](../src/main.rs#L309)) and `POST /api/v1/execute/test-urls` (IsoBox
downloads each input from a URL first, [main.rs:348](../src/main.rs#L348)). Both
degenerate into the same `TestCase` list, with no `expected_output` (exit-code-0 = pass).

### J3 — "What languages can I offer?" (client capability discovery)
A gRPC client calls `GetSupportedLanguages` and receives name, display name, Docker
image, and whether compilation is required ([grpc.rs:120](../src/grpc.rs#L120)).
⚠️ This list is hardcoded to 10 languages and drifts from the real registry — see §9.

### J4 — "Deploy and keep it healthy" (operator)
1. `docker compose up` — mounts the host Docker socket so the service can launch
   sibling containers ([docker-compose.yml](../docker-compose.yml)).
2. Configure auth via env vars (`AUTH_TYPE`, `API_KEYS`, `JWT_*`).
3. Monitor via `GET /health` (HTTP) or the gRPC `HealthCheck` RPC (adds version+uptime).
4. Releases: pushing a `v*` tag builds and publishes a multi-arch image to GHCR
   ([.github/workflows/docker-publish.yml](../.github/workflows/docker-publish.yml)).

### J5 — "Add language X" (contributor)
Add one tuple (name, image, filename, run command, optional compile command) to the
appropriate `register_*_languages` function in the
[`LanguageRegistry`](../src/executor.rs#L242). No other code changes needed for the
HTTP path.

---

## 3. Functional requirements

| # | Requirement | Journey | Status | Evidence |
|---|-------------|---------|--------|----------|
| FR1 | Execute arbitrary source code in a supported language, return stdout/stderr/exit code/wall time | J1 | ✅ | [executor.rs:862](../src/executor.rs#L862) |
| FR2 | Support a broad language set | J1 | ✅ 36 languages registered (python, node, rust, go, java, c, cpp, csharp, typescript, haskell, elixir, sql, cobol, fortran, …) | [executor.rs:247–641](../src/executor.rs#L247) |
| FR3 | Compile-then-run for compiled languages | J1, J2 | ✅ | [executor.rs:911](../src/executor.rs#L911), [executor.rs:1123](../src/executor.rs#L1123) |
| FR4 | Run code against multiple test cases with stdin input and expected-output comparison | J2 | ✅ HTTP only | [executor.rs:897](../src/executor.rs#L897) |
| FR5 | Per-test-case timeout and memory overrides | J2 | ✅ | [executor.rs:999–1008](../src/executor.rs#L999) |
| FR6 | Test inputs from inline files and remote URLs | J2 | ✅ | [main.rs:309](../src/main.rs#L309), [main.rs:348](../src/main.rs#L348) |
| FR7 | Authentication: API key | all | ✅ | [main.rs:73](../src/main.rs#L73) |
| FR8 | Authentication: JWT (RS256 via Google/Firebase certs) | all | ⚠️ works but the key endpoint is hardcoded to Google securetoken | [main.rs:197](../src/main.rs#L197) |
| FR9 | Authentication: OAuth2 (Firebase et al.) | all | ❌ mock — accepts any non-empty token not prefixed `invalid-` | [main.rs:160–177](../src/main.rs#L160) |
| FR10 | Authentication: mTLS | all | ❌ documented; only exists in a dormant, never-compiled module | [src/auth/strategies/mtls.rs](../src/auth/strategies/mtls.rs), §9 |
| FR11 | Same execution capability over gRPC | J1 | ⚠️ execute + health + language list only; **no test cases** ([grpc.rs:58](../src/grpc.rs#L58)), API-key auth only ([grpc.rs:32](../src/grpc.rs#L32)), `resource_limits` in the proto request ignored |
| FR12 | Health/liveness reporting | J4 | ✅ | [main.rs:253](../src/main.rs#L253), [grpc.rs:104](../src/grpc.rs#L104) |
| FR13 | Code deduplication / result caching | J1 | ❌ README claims it; `/admin/dedup/stats` returns "not implemented in simplified version" | [main.rs:276](../src/main.rs#L276) |

## 4. Non-functional requirements

| # | Requirement | How the repo achieves it (or doesn't) |
|---|-------------|----------------------------------------|
| NFR1 | **Isolation** — untrusted code must not touch the host or other tenants | One fresh container per execution, `--network none`, `--cap-drop ALL`, `--security-opt no-new-privileges` ([executor.rs:104–154](../src/executor.rs#L104)). ⚠️ Weakened by host `/tmp` being mounted rw into every container and by running as root inside the container — see §9. |
| NFR2 | **Resource capping** — runaway code must be bounded | Defaults: 5 s CPU / 10 s wall / 128 MB mem / 64 MB stack / 50 procs / 100 fds ([executor.rs:62–75](../src/executor.rs#L62)); Go and a few heavy languages get raised per-language limits ([executor.rs:612](../src/executor.rs#L612)). Enforced via `--memory` + `--ulimit`, wall clock via `tokio::time::timeout`. |
| NFR3 | **Statelessness / horizontal scale** | No DB, no shared state; any replica can serve any request. Scale by running more instances behind an LB. |
| NFR4 | **Latency** | No pooling/warm containers: every request pays `docker run` cold-start, and the first request per language pays an image pull. Test cases run **sequentially** ([executor.rs:942](../src/executor.rs#L942)), so J2 latency is O(N cases). |
| NFR5 | **Observability** | `env_logger` + Actix request logging; wall time measured per run. `memory_used` is **never measured** — always `null`/0 ([executor.rs:1177](../src/executor.rs#L1177)). |
| NFR6 | **Portability / ops simplicity** | Single static-ish binary in a Debian slim image; talks to Docker via the mounted host socket (no DinD daemon). CI gates on `clippy -D warnings`, `fmt --check`, and unit tests. |
| NFR7 | **Trust model** | The service itself holds the host Docker socket ⇒ IsoBox is root-equivalent on its host. Isolation protects the host *from submitted code*, not from IsoBox. Deploy on dedicated hosts. |

---

## 5. High-level design

```mermaid
flowchart TB
    subgraph Clients
        H["HTTP client (IDE / judge backend)"]
        G["gRPC client"]
    end

    subgraph "IsoBox process (one binary)"
        REST["Actix-Web REST :8000<br/>main.rs routes /api/v1/*"]
        GRPC["Tonic gRPC :50051<br/>grpc.rs CodeExecutionServiceImpl"]
        AUTH["Inline auth<br/>apikey | jwt | oauth2(mock) | none"]
        EXEC["CodeExecutor (executor.rs)"]
        REG["LanguageRegistry<br/>36 language configs"]
        FM["FileManager<br/>/tmp/isobox-&lt;uuid&gt;"]
        DX["DockerExecutor<br/>builds + runs docker CLI"]
    end

    subgraph "Host Docker daemon (via mounted socket)"
        C1["one-shot container<br/>--rm --network none --cap-drop ALL<br/>--memory / --ulimit limits"]
    end

    H --> REST --> AUTH
    G --> GRPC --> AUTH
    AUTH --> EXEC
    EXEC --> REG
    EXEC --> FM
    EXEC --> DX --> C1
    C1 -- "stdout / stderr / exit code" --> DX
```

Primary request lifecycle (J2, the richest path):

```mermaid
sequenceDiagram
    participant C as Client
    participant M as main.rs handler
    participant E as CodeExecutor
    participant F as FileManager
    participant D as Docker daemon

    C->>M: POST /api/v1/execute/test-cases {language, code, test_cases}
    M->>M: authenticate_request() — env-driven strategy
    M->>E: execute(ExecuteRequest)
    E->>E: LanguageRegistry lookup (404-equivalent if unknown)
    E->>F: create /tmp/isobox-<uuid>/, write code file (+fsync +read-back verify)
    alt compiled language
        E->>D: docker run <image> <compile_command>
        D-->>E: compile output (non-zero ⇒ return stderr, skip tests)
    end
    loop each test case, sequentially
        E->>D: docker run -i --network none --cap-drop ALL ... <image> <run_command>
        Note over E,D: test input piped to stdin,<br/>wall-clock timeout via tokio::time::timeout
        D-->>E: stdout / stderr / exit code
        E->>E: passed = trim(stdout) == trim(expected) && exit == 0
    end
    E->>F: cleanup temp dir
    E-->>M: ExecuteResponse{aggregated stdout, test_results[]}
    M-->>C: 200 JSON
```

Design shape in one sentence: **a thin dual-protocol API shell around one orchestrator
(`CodeExecutor`) that treats the Docker CLI as its sandbox primitive.**

---

## 6. Low-level design

Read in this order; each component maps 1:1 to a type in the code.

### 6.1 Entry point & HTTP layer — [`src/main.rs`](../src/main.rs)

- Startup ([main.rs:402](../src/main.rs#L402)): init logging → log auth config →
  **hard preflight: exit(1) if `docker --version` fails** ([main.rs:433](../src/main.rs#L433)) →
  spawn Tonic gRPC server as a tokio task → run Actix HTTP server → `tokio::select!`
  ends the process if either server dies.
- Routes ([main.rs:480–500](../src/main.rs#L480)):

| Method/Path | Handler | Notes |
|---|---|---|
| `POST /api/v1/execute` | `execute_code` | body = `ExecuteRequest` |
| `POST /api/v1/execute/test-cases` | `execute_with_test_cases` | inline cases with expected output |
| `POST /api/v1/execute/test-files` | `execute_with_test_files` | files → cases, pass = exit 0 |
| `POST /api/v1/execute/test-urls` | `execute_with_test_urls` | server-side download ([main.rs:396](../src/main.rs#L396)); ⚠️ SSRF surface — any URL fetched with no allowlist |
| `GET /health` | `health_check` | static JSON |
| `GET /auth/status` | `auth_status` | echoes env config |
| `GET /admin/dedup/stats` | `dedup_stats` | stub, dedup not implemented |

- Every execute handler re-runs `authenticate_request()` inline (no middleware), then
  delegates to the shared `Arc<CodeExecutor>`.

### 6.2 Authentication (the live one) — [`main.rs:50–230`](../src/main.rs#L50)

Strategy chosen per-request from env (`AUTH_ENABLED`, `AUTH_TYPE`):

- **apikey** (default): `X-API-Key` header must match one of the comma-separated
  `API_KEYS` ([main.rs:73](../src/main.rs#L73)). Plain `contains` check.
- **jwt**: `Authorization: Bearer` → RS256-validated against `JWT_ISSUER_URL` +
  `JWT_AUDIENCE`, public keys fetched **per request** from a hardcoded Google
  securetoken x509 URL ([main.rs:197](../src/main.rs#L197)) — i.e. Firebase/Google
  tokens only, and no key caching.
- **oauth2**: mock (see FR9/§9). **none**: allow all. Unknown values fall back to apikey.

The gRPC server does its own, different check: raw API key in the `authorization`
metadata, regardless of `AUTH_TYPE` ([grpc.rs:32–49](../src/grpc.rs#L32)).

### 6.3 The executor core — [`src/executor.rs`](../src/executor.rs)

Five collaborators, all in one file:

1. **`LanguageRegistry`** ([:242](../src/executor.rs#L242)) — `HashMap<String, LanguageConfig>`
   built at startup from four `register_*` functions (scripting / compiled / functional /
   other). A `LanguageConfig` is `{docker_image, file_name, run_command, compile_command?,
   resource_limits?}`. Example: rust = image `rust:alpine`, compile
   `sh -lc "cp /workspace/main.rs /tmp/ && rustc /tmp/main.rs -o /tmp/main"`, run
   `/tmp/main` ([executor.rs:368](../src/executor.rs#L368)).

2. **`ResourceLimits`** ([:52](../src/executor.rs#L52)) — Judge0-inspired defaults
   (§NFR2); per-language overrides for go/java/etc.; per-test-case overrides for
   timeout/memory ([:999](../src/executor.rs#L999)).

3. **`DockerCommandBuilder`** ([:79](../src/executor.rs#L79)) — fluent builder producing
   the argv for `docker run`. The security posture lives here
   ([:104–154](../src/executor.rs#L104)): `--memory <n>b`, `--ulimit cpu/stack/nproc/nofile`,
   `--network none` (unless `enable_network`), `--security-opt no-new-privileges`,
   `--cap-drop ALL`. `build_docker_command` ([:807](../src/executor.rs#L807)) adds the
   standard mounts: job dir → `/workspace` (cwd), **host `/tmp` → `/tmp`**, and
   `--user 0:0` (root in container).

4. **`FileManager`** ([:645](../src/executor.rs#L645)) — creates
   `${TMPDIR}/isobox-<uuid>` on the host, writes the code file with fsync **and a
   read-back verification** ([:682–718](../src/executor.rs#L682)), deletes the dir after
   execution. The paranoia (plus a 100 ms sleep before running,
   [:1117](../src/executor.rs#L1117)) exists because the file must be visible to the
   Docker daemon through the bind mount — a Docker-socket-architecture consequence:
   the path must mean the same thing to the service container and the host daemon
   (hence compose mounts `/tmp:/tmp` into the IsoBox container itself).

5. **`DockerExecutor`** ([:734](../src/executor.rs#L734)) — runs the docker CLI via
   `std::process::Command` inside `tokio::task::spawn_blocking`, wrapped in
   `tokio::time::timeout` for the wall clock. Two variants: plain
   ([:737](../src/executor.rs#L737)) and stdin-piped for test inputs
   ([:761](../src/executor.rs#L761)).

**`CodeExecutor::execute`** ([:862](../src/executor.rs#L862)) orchestrates:
lookup → uuid job dir → branch:

- *No test cases* → `execute_in_container` ([:1099](../src/executor.rs#L1099)):
  write file → optional compile (same container config, cwd `/workspace`) → run →
  capture output.
- *Test cases* → `execute_with_test_cases` ([:897](../src/executor.rs#L897)):
  write file → optional compile **once** (note: uses cwd `/tmp` via
  `build_docker_compile_command`, [:825](../src/executor.rs#L825)) → for each case
  sequentially: apply per-case limits, run with stdin, compare
  `stdout.trim() == expected.trim() && exit_code == 0`
  ([:1055](../src/executor.rs#L1055)), aggregate a human-readable combined stdout with
  `=== Test Case: name ===` headers; overall `exit_code = 1` if any case failed.

Cleanup always runs after either branch ([:883](../src/executor.rs#L883)).

### 6.4 gRPC layer — [`src/grpc.rs`](../src/grpc.rs) + [`proto/isobox.proto`](../proto/isobox.proto)

`CodeExecutionServiceImpl` wraps the same `Arc<CodeExecutor>`. Three RPCs:
`ExecuteCode` (maps proto ↔ internal types; sets `test_cases: None`; maps
`ExecutionError` variants to a proto `ExecutionStatus` enum), `HealthCheck`
(version + uptime), `GetSupportedLanguages` (hardcoded list). The proto's
`ResourceLimits` request field ([isobox.proto:36](../proto/isobox.proto#L36)) is
accepted on the wire but never read by the server. Codegen: `build.rs` + `tonic-build`
→ `src/generated.rs` (**never hand-edit**).

### 6.5 The dormant `src/auth/` module — ~2,600 lines of dead code

[`src/auth/`](../src/auth/) contains a full-featured auth architecture:
`AuthService` + `AuthStrategyFactory` ([auth/mod.rs:20](../src/auth/mod.rs#L20)),
five pluggable `AuthStrategy` implementations (apikey/jwt/oauth2/mtls/none),
Actix middleware, an auth result cache, and the dedup cache. **None of it compiles into
the binary**: neither `main.rs` nor `lib.rs` declares `mod auth`. It is the
"real" design the inline auth in `main.rs` is a simplification of. Treat it as a
design reference / revival candidate, not as running code.

---

## 7. API & data contracts

Internal request/response types ([executor.rs:9–48](../src/executor.rs#L9)):

```jsonc
// POST /api/v1/execute/test-cases
{
  "language": "python",
  "code": "import sys...",
  "test_cases": [{
    "name": "t1", "input": "1 2 3",
    "expected_output": "6",        // optional; absent ⇒ pass = exit 0
    "timeout_seconds": 5,          // optional per-case override
    "memory_limit_mb": 128         // optional per-case override
  }]
}
// Response
{
  "stdout": "=== Test Case: t1 ===\n6\n", "stderr": "",
  "exit_code": 0,                  // 1 if ANY case failed
  "time_taken": null, "memory_used": null,   // per-case times inside test_results
  "test_results": [{ "name": "t1", "passed": true, "actual_output": "6\n", ... }]
}
```

Error taxonomy (`ExecutionError`, [executor.rs:184](../src/executor.rs#L184)):
`UnsupportedLanguage`, `TempDirectoryCreation`, `FileWrite`, `Execution`, `TaskJoin`,
`Timeout` — all currently surface over HTTP as a generic `500 {"error": "Execution
failed"}` ([main.rs:246](../src/main.rs#L246)); gRPC maps them to the proto status enum.
Compile failures are **not** errors: they come back `200` with the compiler's stderr and
its exit code.

## 8. Configuration & deployment

Env vars actually read by the live code path:

| Var | Default | Read at |
|---|---|---|
| `AUTH_ENABLED` | `true` | [main.rs:52](../src/main.rs#L52) |
| `AUTH_TYPE` | `apikey` | [main.rs:62](../src/main.rs#L62) — `none`/`apikey`/`jwt`/`oauth2`; anything else → apikey |
| `API_KEYS` | `default-key` | [main.rs:85](../src/main.rs#L85), [grpc.rs:41](../src/grpc.rs#L41) — comma-separated |
| `JWT_ISSUER_URL`, `JWT_AUDIENCE` | empty | [main.rs:122](../src/main.rs#L122) |
| `OAUTH2_PROVIDER` (+client id/secret, unused) | `firebase` | [main.rs:156](../src/main.rs#L156) |
| `PORT` | `8000` | [main.rs:457](../src/main.rs#L457) |
| `GRPC_PORT` | `50051` | [main.rs:458](../src/main.rs#L458) — compose overrides to 9000 |

(`DEDUP_*`, `API_KEY_HEADER`, `EXECUTION_MODE`, `CONTAINER_RUNTIME`, `CORS_*` appear in
docs/CLAUDE.md but are **not** read anywhere in `src/` today.)

Deployment story: multi-stage [Dockerfile](../Dockerfile) (rust builder → debian slim
runtime with the docker CLI installed); [docker-compose.yml](../docker-compose.yml)
mounts `/var/run/docker.sock` (sibling-container pattern, not DinD) and `/tmp:/tmp`
(so job dirs resolve identically for the service and the host daemon). CI
([docker-publish.yml](../.github/workflows/docker-publish.yml)): every push runs
build + unit tests + `clippy -D warnings` + `fmt --check` + a test image build; `v*`
tags publish multi-arch images to GHCR. Build prereq: `protoc` must be installed.

---

## 9. Docs vs. code drift & sharp edges

The highest-value section for a new engineer. Verified, not speculative, unless marked.

**Drift (docs say X, code does Y):**
1. **`src/auth/` is never compiled** — no `mod auth` in `main.rs`/`lib.rs`. README's
   "multi-authentication support" table describes this dormant module; live auth is the
   simpler inline version. mTLS therefore does not exist at runtime.
2. **Dedup/caching doesn't exist** despite README features/env-var docs
   ([main.rs:276](../src/main.rs#L276) returns a "not implemented" stub).
3. **OAuth2 auth is a mock**: any non-empty token not starting with `invalid-` is
   accepted ([main.rs:160–177](../src/main.rs#L160)). Do not put `AUTH_TYPE=oauth2`
   in front of anything real.
4. **gRPC `GetSupportedLanguages` is hardcoded** to 10 languages with images that
   disagree with the registry (e.g. claims `python:3.11-slim`/`rust:1.70-slim`; registry
   uses `python:3.11`/`rust:alpine`; registry actually has 36 languages).
5. README quick-start references `docker-compose-with-auth.yml`,
   `docker-compose-firebase.yml`, and `./quick-test.sh`-style scripts that are not in
   the repo; default gRPC port is 50051 in code, 9000 only via compose env.
6. Proto `ResourceLimits` request field is silently ignored by the server.

**Sharp edges (design consequences to keep in mind):**
7. **Timeout doesn't kill the container.** The wall-clock timeout wraps a
   `spawn_blocking` thread; when it fires, the future is dropped but the thread and the
   `docker run` child keep running ([executor.rs:737–759](../src/executor.rs#L737)).
   CPU-bound code is eventually stopped by the `cpu` ulimit, but code that *sleeps*
   (near-zero CPU) can leave containers running indefinitely — a resource leak under
   adversarial input.
8. **Host `/tmp` is mounted rw into every execution container**
   ([executor.rs:815](../src/executor.rs#L815)), and job dirs live in `/tmp/isobox-*`.
   Submitted code can read/modify other concurrent jobs' code and artifacts, and write
   root-owned files to host `/tmp` (containers run `--user 0:0`,
   [executor.rs:818](../src/executor.rs#L818)).
9. **Rust builds to the shared path `/tmp/main`** ([executor.rs:377](../src/executor.rs#L377)):
   two concurrent Rust submissions race on the same binary.
10. *(suspected)* In the test-case path, compilation runs with cwd `/tmp`
    ([executor.rs:825–841](../src/executor.rs#L825)) while sources sit in `/workspace`;
    languages whose compile command uses a relative filename (`gcc main.c`,
    `javac Main.java`) likely fail there — Rust works only because its compile command
    `cp`s from `/workspace` explicitly. Worth a quick repro; CI only covers
    python/node/rust/go for multi-test-case runs.
11. `memory_used` is always null/0; test cases run sequentially; every run pays
    container cold-start (and possibly an image pull on first use of a language).
12. `/api/v1/execute/test-urls` fetches arbitrary URLs server-side — an SSRF surface
    if IsoBox runs inside a privileged network.
13. Holding the Docker socket makes the IsoBox container root-equivalent on its host
    (NFR7): isolate the host, don't co-tenant it.

---

## 10. Guided code-reading path

1. [`proto/isobox.proto`](../proto/isobox.proto) (82 lines) — the cleanest statement of
   the domain model.
2. [`src/main.rs`](../src/main.rs) — routes, inline auth, startup/preflight. Notice:
   auth is per-handler, not middleware; the Docker preflight `exit(1)`.
3. [`src/executor.rs`](../src/executor.rs) top-to-bottom **skipping the language tables
   on first pass** — builder (security flags), FileManager (why the fsync paranoia),
   DockerExecutor (where the timeout really lives), then `CodeExecutor::execute*`.
4. [`src/grpc.rs`](../src/grpc.rs) — spot the three gRPC-vs-HTTP asymmetries yourself
   (auth, test cases, hardcoded languages); you now know the whole live system.
5. Skim [`src/auth/mod.rs`](../src/auth/mod.rs) to understand the intended architecture
   that isn't wired up.

**Good first contributions:** repro/fix #10 (compile cwd for C/C++/Java with test
cases); kill the container on timeout (run with `--name isobox-<uuid>` + `docker kill`
on the timeout branch); make `GetSupportedLanguages` derive from the `LanguageRegistry`
instead of the hardcoded list; per-job compile output paths to fix #9.
