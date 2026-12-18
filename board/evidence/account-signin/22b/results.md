# account-signin 22b: bb login legacy fallback

**Cause in one line:** `open::that` in `bb login` waits for the opener (`xdg-open`, a browser that stays in the foreground) and ran before the wait for the approval, so a helper that never returns stalled the sign-in after the code was printed. The old WebSocket round itself is fine: it completes against server main.

Fix: both flows open the browser on their own thread (`open_in_background` in src/commands/login.rs).
Test: tests/legacy_login_real_server.rs (ignored, env-driven): plays the signed-in browser (signup, step-up, cli-session, cli-authorize with core's `encrypt_for_requester`) against a real server; BB_REAL_BLOCKING_OPENER=1 puts a never-returning xdg-open on PATH with a DISPLAY set.

## Runs (Legion, local stack, scratch HOME, @beebeeb.io only)
- Before the fix, blocking opener, server main def06e45 (no Redis): bb never finished (60 s) - reproduced.
- After the fix, bb login (legacy) vs server main def06e45, blocking opener: 3/3 completed ("Logged in as").
  Also green: headless, 25 s approval delay, with and without Redis; released bb (cli main) headless also 1/1 (headless never hit the opener).
- New flow vs server integ 6ded8602: 3/3 reach discovery, print code, poll /oauth/token. NOT run to approval: the approver needs an OPAQUE account and a pty password prompt (`bb devices approve`); this stack has no seeded OPAQUE account (stack.sh seed needs the web vault). Unit/mocked tests of the new flow stay green.
- Done check: cargo test 1354 passed / 0 failed; cargo clippy --all-targets -- -D warnings clean.
