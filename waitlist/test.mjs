// Run after cargo build. This suite binds loopback only and never delivers email.
import { strict as assert } from "node:assert";
import { spawn } from "node:child_process";
import { createServer } from "node:http";
import { once } from "node:events";

let admin = false;
let signouts = 0;
let joins = 0;
const provider = createServer(async (req, res) => {
  assert.equal(req.headers.apikey, "sb_publishable_fixture");
  const chunks = [];
  for await (const chunk of req) chunks.push(chunk);
  const data = JSON.parse(Buffer.concat(chunks).toString() || "{}");
  const reply = (value, status = 200) =>
    res
      .writeHead(status, { "Content-Type": "application/json" })
      .end(JSON.stringify(value));
  const path = req.url.split("?")[0];
  if (path === "/rest/v1/waitlist_state")
    return reply([{ active: true, joined: 7, access_revision: 2 }]);
  if (path === "/auth/v1/otp") {
    assert.equal(data.create_user, true);
    assert.equal(data.data.waitlist_name, "Mia");
    return reply({});
  }
  if (path === "/auth/v1/verify") {
    assert.equal(data.type, "email");
    if (data.token !== "246810")
      return reply(
        { error_code: "otp_expired", message: "private provider detail" },
        403,
      );
    return reply({
      access_token: "private-access",
      refresh_token: "private-refresh",
      expires_in: 3600,
      user: { user_metadata: { waitlist_name: "Mia" } },
    });
  }
  assert.equal(req.headers.authorization, "Bearer private-access");
  if (path === "/auth/v1/logout") {
    signouts++;
    return reply({});
  }
  if (path === "/rest/v1/rpc/waitlist_join") {
    assert.deepEqual(data, {
      display_name: "Mia",
      agreed_version: "2026-12-25",
      invite: "friend",
    });
    joins++;
    return reply({ admin: false, entry: { name: "Mia" } });
  }
  if (path === "/rest/v1/rpc/waitlist_is_admin") return reply(admin);
  if (path === "/rest/v1/rpc/waitlist_admin_switch") {
    assert.deepEqual(data, { turn_on: false, send_launch: false });
    return res.writeHead(204).end();
  }
  if (path === "/functions/v1/waitlist-mail")
    return reply({ sent: 2, more: false });
  throw Error("Unexpected upstream path: " + path);
});
provider.listen(0, "127.0.0.1");
await once(provider, "listening");
const origin = "http://127.0.0.1:4500";
const desktop = {
  platform: "windows", architecture: "x64", version: "0.1.1",
  url: "https://example.org/RunlySetup.exe", sha256: "a".repeat(64),
};
const local = { ...desktop, edition: "local", url: "https://example.org/Local.exe" };
const child = spawn(process.argv[2], [], {
  env: {
    ...process.env,
    RUNLY_ORIGIN: origin,
    RUNLY_DOWNLOADS_JSON: JSON.stringify([desktop, local]),
    RUNLY_WAITLIST_PORT: "0",
    SUPABASE_URL: "http://127.0.0.1:" + provider.address().port,
    SUPABASE_PUBLISHABLE_KEY: "sb_publishable_fixture",
  },
  stdio: ["ignore", "pipe", "inherit"],
});
try {
  const [chunk] = await once(child.stdout, "data", {
    signal: AbortSignal.timeout(8000),
  });
  const url =
    "http://" + chunk.toString().trim().split(" ").at(-1) + "/v1/waitlist";
  for (const [path, release] of [["/v1/downloads", desktop], ["/v1/downloads/local", local]]) {
    const response = await fetch(new URL(path, url));
    assert.equal(response.status, 200);
    assert.equal(response.headers.has("set-cookie"), false);
    assert.deepEqual(await response.json(), { releases: [release] });
  }
  let cookie = "";
  let lastCookie;
  const call = async (action, args = {}, status = 200, headers = {}) => {
    const response = await fetch(url, {
      method: "POST",
      headers: {
        "content-type": "application/json",
        origin,
        "x-real-ip": "127.0.0.1",
        "x-runly-request": "waitlist",
        cookie,
        ...headers,
      },
      body: JSON.stringify({ action, ...args }),
    });
    const text = await response.text();
    assert.equal(response.status, status, action + " " + text);
    assert.equal(response.headers.get("cache-control"), "no-store");
    assert.doesNotMatch(text, /private|access_token|refresh_token/);
    lastCookie = response.headers.get("set-cookie");
    return response.headers.get("content-type")?.includes("application/json")
      ? JSON.parse(text)
      : null;
  };
  assert.deepEqual(await call("state"), {
    active: true,
    joined: 7,
    revision: 2,
    signedIn: false,
  });
  await call("state", {}, 403, { origin: "https://other.example" });
  await call("signOut", {}, 403, { "x-runly-request": "" });
  await call("me", {}, 401, { authorization: "Bearer private-access" });
  await call("arbitrary_rpc", {}, 422);
  await call("join", { name: "Mia", version: "2026-12-25", invite: "" }, 401);
  const email = "mia@example.test";
  await call("sendCode", { email, name: "Mia" });
  await call("sendCode", { email, name: "Mia" }, 429);
  assert.deepEqual(await call("checkCode", { email, code: "111111" }, 400), {
    error: "code",
  });
  assert.equal(lastCookie, null);
  await call("checkCode", { email, code: "246810" });
  assert.match(
    lastCookie,
    /^__Host-runly-waitlist=[0-9a-f-]+; Path=\/; HttpOnly; Secure; SameSite=Strict; Max-Age=/,
  );
  cookie = lastCookie.split(";")[0];
  assert.equal((await call("state")).signedIn, true);
  assert.equal((await call("pending")).name, "Mia");
  await call("join", { name: "Mia", version: "stale", invite: "" }, 400);
  await call("join", { name: "Mia", version: "2026-12-25", invite: "friend" });
  assert.equal(joins, 1);
  await call("deliver", {}, 403);
  await call("setActive", { active: false, send: false }, 403);
  admin = true;
  await call("setActive", { active: false, send: false });
  assert.deepEqual(await call("deliver"), { sent: 2, more: false });
  await call("signOut");
  assert.match(lastCookie, /Max-Age=0/);
  assert.equal(signouts, 1);
  await call("me", {}, 401);
  console.log(
    "RunlyServer signup, OTP, origin, cookie, throttling, join, admin and logout passed.",
  );
} finally {
  child.kill();
  provider.close();
}
