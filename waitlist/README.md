# RunlyServer waitlist profile

This Rust service exposes a same-origin JSON endpoint at `POST /v1/waitlist`. It owns email registration, OTP verification and session management for the prelaunch queue. It does not enable product accounts, payments or inference.

## Desktop releases

The two public GET routes work independently of waitlist membership.
Configure `RUNLY_DOWNLOADS_JSON` in the service environment as an array.
It defaults to an empty array. Entries with no edition or edition `desktop`
appear at `/v1/downloads`. Entries with edition `local` appear only at
`/v1/downloads/local`. Both catalogs are public. Use direct HTTPS URLs
without redirects and the SHA-256 of the final installer. Never include
private URLs or credentials. Replace the example URL and digest before use.

```json
[{"edition":"local","version":"0.1.1","platform":"windows","architecture":"x64","url":"https://downloads.example.org/0.1.1/RunlySetup.exe","sha256":"replace with the 64 hex digits of the final file hash"}]
```

Deploy the updated service and Caddyfile together. Validate the Caddyfile,
restart the service and check both responses before announcing a release.

## Deploy

1. Build with `cargo build --release --locked` in this directory as an unprivileged user. Install the binary at `/var/www/Runly/bin/runly-server-waitlist`.
2. Set only `SUPABASE_URL` and `SUPABASE_PUBLISHABLE_KEY` in a root-owned file at `/etc/runly/waitlist.env` with mode 0600. Never set a service role key. Apply the RunlyWeb waitlist migrations, configure both email templates for OTP, and configure the mail function in Supabase.
3. Create the unprivileged service user `runlywait` and install the included systemd unit. Enable it and check `http://127.0.0.1:8787/healthz`. That route checks process health only.
4. Serve the production RunlyWeb static build from `/var/www/Runly/current` using the included Caddyfile. Keep the service on loopback. The proxy sets X-Real-IP from the connection and only trusts CF-Connecting-IP from Cloudflare networks. Keep the network list current. Validate the new configuration before reloading Caddy.
5. Check the state action through the public domain, then sign in at `/waitlist/admin` to manage access. Starting or stopping the waitlist does not deploy other services.

Only a random, host-only HttpOnly cookie reaches the browser. Supabase tokens and rate limits live in memory on one instance. Restarting the service signs users out. Sessions expire in at most one hour. The user-scoped Supabase token is used for every private RPC, and admin operations are checked again in the database. Previously distributed publishable keys remain usable until retired. Keep database access policies in force.

## Local verification

Build with `cargo build --locked`, then run `node test.mjs target/debug/runly-server-waitlist` with Node 24. This uses a disposable loopback provider and sends no email. Only debug builds allow a loopback provider and test origin.
