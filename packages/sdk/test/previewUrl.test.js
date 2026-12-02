import { test } from "node:test";
import assert from "node:assert/strict";
import http from "node:http";
import { Sandbox } from "../dist/index.js";

/** A daemon stand-in for POST /sandboxes/:id/preview-url that records what it was sent. */
async function fakeDaemon(reply) {
  const seen = { path: undefined, body: undefined, auth: undefined, requests: 0 };
  const server = http.createServer((req, res) => {
    let raw = "";
    req.on("data", (c) => (raw += c));
    req.on("end", () => {
      seen.requests += 1;
      seen.path = req.url;
      seen.auth = req.headers.authorization;
      seen.body = JSON.parse(raw);
      res.writeHead(reply.status ?? 200, { "content-type": "application/json" });
      res.end(JSON.stringify(reply.body));
    });
  });
  await new Promise((r) => server.listen(0, "127.0.0.1", r));
  return { seen, baseUrl: `http://127.0.0.1:${server.address().port}`, close: () => server.close() };
}

const SIGNED = { signature: "1700000900.abcdef", expires_at_unix: 1700000900 };
const UNSIGNED = { signature: null, expires_at_unix: null };

test("previewUrl asks the daemon for a signature and puts it in the URL as sk_sig, never the auth token", async () => {
  const d = await fakeDaemon({ body: SIGNED });
  try {
    const url = await Sandbox.attach("sbx-1", { baseUrl: d.baseUrl, authToken: "secret123" }).previewUrl(3000);
    assert.equal(url, `${d.baseUrl}/sandboxes/sbx-1/preview/3000/?sk_sig=1700000900.abcdef`);
    assert.equal(url.includes("secret123"), false);
    assert.equal(d.seen.path, "/sandboxes/sbx-1/preview-url");
    assert.deepEqual(d.seen.body, { port: 3000 });
    assert.equal(d.seen.auth, "Bearer secret123");
  } finally { d.close(); }
});

test("previewUrl has no query string when the daemon has no auth (null signature)", async () => {
  const d = await fakeDaemon({ body: UNSIGNED });
  try {
    assert.equal(await Sandbox.attach("sbx-1", { baseUrl: d.baseUrl }).previewUrl(3000), `${d.baseUrl}/sandboxes/sbx-1/preview/3000/`);
  } finally { d.close(); }
});

test("previewUrl adds a leading slash to a path that's missing one and keeps one that has it", async () => {
  const d = await fakeDaemon({ body: UNSIGNED });
  try {
    const sb = Sandbox.attach("sbx-1", { baseUrl: d.baseUrl });
    assert.equal(await sb.previewUrl(3000, { path: "api/health" }), `${d.baseUrl}/sandboxes/sbx-1/preview/3000/api/health`);
    assert.equal(await sb.previewUrl(3000, { path: "/api/health" }), `${d.baseUrl}/sandboxes/sbx-1/preview/3000/api/health`);
  } finally { d.close(); }
});

test("previewUrl combines a custom path with the signature", async () => {
  const d = await fakeDaemon({ body: SIGNED });
  try {
    const url = await Sandbox.attach("sbx-1", { baseUrl: d.baseUrl }).previewUrl(3000, { path: "/app" });
    assert.equal(url, `${d.baseUrl}/sandboxes/sbx-1/preview/3000/app?sk_sig=1700000900.abcdef`);
  } finally { d.close(); }
});

test("ttlSecs is sent as ttl_secs and omitted when unset", async () => {
  const d = await fakeDaemon({ body: SIGNED });
  try {
    const sb = Sandbox.attach("sbx-1", { baseUrl: d.baseUrl });
    await sb.previewUrl(3000, { ttlSecs: 60 });
    assert.deepEqual(d.seen.body, { port: 3000, ttl_secs: 60 });
    await sb.previewUrl(3000);
    assert.equal("ttl_secs" in d.seen.body, false);
  } finally { d.close(); }
});

test("previewUrl URI-encodes the sandbox id in both the request and the URL", async () => {
  const d = await fakeDaemon({ body: UNSIGNED });
  try {
    const url = await Sandbox.attach("weird id/with:chars", { baseUrl: d.baseUrl }).previewUrl(3000);
    assert.equal(url, `${d.baseUrl}/sandboxes/weird%20id%2Fwith%3Achars/preview/3000/`);
    assert.equal(d.seen.path, "/sandboxes/weird%20id%2Fwith%3Achars/preview-url");
  } finally { d.close(); }
});

test("previewUrl rejects an out-of-range or non-integer port before any request", async () => {
  const d = await fakeDaemon({ body: UNSIGNED });
  try {
    const sb = Sandbox.attach("sbx-1", { baseUrl: d.baseUrl });
    for (const bad of [0, 65536, 3.5, -1]) {
      await assert.rejects(sb.previewUrl(bad), RangeError);
    }
    assert.equal(d.seen.requests, 0);
  } finally { d.close(); }
});
