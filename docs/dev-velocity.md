# Rapid Development & Multi-Agent UX Testing

This guide documents the fast inner-loop workbench, automated visual/functional pre-flight verifier, live co-interactive mock user co-driver, and unattended multi-agent simulators.

All tools preserve the security invariants in [AGENTS.md](../AGENTS.md): synthetic mode is the default, `--accounts` never falls back to launcher auth, credentials never enter Git, URLs, logs, or Playwright traces, and every PR still passes full CI and independent `anvil-review`.

---

## 1. Fast Inner Loop (Sub-Second UI Iteration)

Start a persistent local `tq` backend with Vite HMR (`<200 ms` hot reload, zero Rust rebuilds, live sessions stay open):

```bash
# Default synthetic workbench + website preview
./scripts/dev-workbench start --accounts --with-website --background

# Expose tailnet-only HTTPS (e.g. https://host.example.ts.net:7314) for phone/laptop testing
./scripts/dev-workbench start --accounts --with-website --tailscale --background

# Inspect running URLs, default room, and 0600 session states
./scripts/dev-workbench status

# Stop all servers, remove ephemeral session states, and tear down workbench Tailscale ports
./scripts/dev-workbench stop
```

- **App (Vite HMR):** `http://127.0.0.1:5173` (proxied to `tq` without rebuilding `crates/terminalq-api/assets/web/`).
- **Tailnet HTTPS (`--tailscale`):** Publishes tailnet-only HTTPS via `tailscale serve` on port `7314` (app) and `7315` (website when `--with-website` is set), passes `--allowed-origin` to `tq` + `allowedHosts` to Vite, fails closed if a port is already mapped, and tears down only its own ports on `stop`.
- **Public site (`website/public/`):** `http://127.0.0.1:8080` when `--with-website` is passed.
- **Pre-seeded `--accounts` personas:** `owner` (`Dev Owner`), `alex_mock` (`Alex (Mock Member)`), and `sam_viewer` (`Sam (Mock Viewer)`), pre-joined to a collaborative **Dev Lounge** room. Ephemeral dev logins are written only to the private `0600` `dev-logins.json` file inside the workbench state directory (never logged or committed; deleted on `stop`).

Fast unit and type checks during iteration:

```bash
npm --prefix apps/web run typecheck:fast   # runs all 3 tsc passes in parallel (~4-5s)
npm --prefix apps/web run test:fast        # 36 files / 601 tests (~4.9s; excludes 19s AST scan)
```

---

## 2. Automated Visual & Functional Pre-Flight (`scripts/ux-verify`)

Before sharing a change, verify zero console/page/HTTP errors, zero WCAG 2.2 axe violations, `320 px` reflow, and capture desktop/tablet/mobile screenshots:

```bash
# Verify the running dev-workbench app
./scripts/ux-verify

# Verify a specific room or persona
./scripts/ux-verify --as alex_mock --room <ROOM_ID>

# Verify the public marketing site (runs scripts/check-website + Playwright audit)
./scripts/ux-verify --website
```

---

## 3. Live Co-Interactive Mock Users (`scripts/mock-user`)

Drive real server-backed counterpart accounts inside the exact same live room while you interact in your browser over SSE:

```bash
# Single on-demand actions
./scripts/mock-user post --body "Can @Atlas verify the latest filing?" --mention atlas
./scripts/mock-user burst --count 5 --interval-ms 800
./scripts/mock-user viewer-try-post

# Live multi-step scenarios while you click/type in the browser
./scripts/mock-user scenario collab --cycles 2 --interval-ms 1500
./scripts/mock-user scenario inbox-noise --cycles 3 --interval-ms 1500
./scripts/mock-user scenario race-conflict
./scripts/mock-user scenario edge-data

# Optional side-by-side browser window for the mock user
./scripts/mock-user watch-peer --as alex_mock
```

---

## 4. Unattended Multi-Agent Simulation (No Human in the Loop)

### A. Parallel Local Loopback Swarm (`scripts/sim-swarm`)

Spawns isolated ephemeral `tq` desks in parallel across Chromium contexts and emits a Trip Report (`trip-report.md` + `trip-report.json` + failure screenshots):

```bash
./scripts/sim-swarm --workers 4 --scenarios all
```

### B. Unattended `https://test.terminalq.dev` Broker (`scripts/test-bed-e2e`)

Authenticates via `POST /api/v1/session/login` from an out-of-repo `0600` config file (never read into LLM context, Git, URLs, or traces), provisions reusable `qa_agent_01..N` member accounts (which survive `terminalq-reset desk`), isolates checks in a 1-hour temporary room, and cleans up ephemeral `storageState` files on exit:

```bash
# Create 0600 template outside the repo
./scripts/test-bed-e2e init-config

# Run unattended multi-agent check against https://test.terminalq.dev
./scripts/test-bed-e2e check --agents 2

# Offline self-test against a fresh local --accounts tq desk (zero network calls)
./scripts/test-bed-e2e self-test --agents 2
```

---

## 5. Two-Speed PR Batching

1. **Iterate rapidly** on a feature branch with `dev-workbench` + `ux-verify` + `mock-user` + `test:fast` / `typecheck:fast`.
2. **Before opening a PR** for a cohesive chunk, run the full authoritative gates once:
   - `npm --prefix apps/web run build` (sync embedded `crates/terminalq-api/assets/web/`)
   - `npm --prefix apps/web run typecheck` and `npm --prefix apps/web test`
   - `cargo fmt --all -- --check`, `cargo clippy --locked --workspace --all-targets -- -D warnings`, `cargo test --locked --workspace`
   - `./scripts/test-e2e` and `./scripts/check-website`
   - Mandatory `anvil-review` on the PR branch.
