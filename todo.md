# VM screen viewer (RFB→WS proxy + noVNC panel)

- [x] 1. Trace subsystem: serve_http router, WS pattern (session_hub), VM instance registry (tools/vm), frontend panel wiring
- [x] 2. architect: data shape (route, address resolution, WS frame protocol, frontend component)
- [x] 3. Throughput checkpoint (4 items)
- [x] 4. Implement: RFB→WS proxy endpoint (serve_http) + VM screen panel (frontend)
- [x] 5. Verify: cargo test --all (all green), tsc --noEmit, npm run build, live RFB handshake against a fake VNC server (full handshake both directions through the WS proxy)
- [x] 6. Deslop + no-comments pass over diff
- [ ] 7. Opening a PR (small commits)
- skip: subagent delegation — runtime has no Agent dispatch tool in this session; I own the diff directly with the same review separation (deslop + no-comments are skill passes I run myself)
