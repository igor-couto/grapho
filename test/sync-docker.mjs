// node test/sync-docker.mjs (Docker Compose 2.24.4+). Only the peers share
// loopback. Each has a separate read-only root, temporary space and volumes.
import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { randomUUID } from "node:crypto";
import path from "node:path";
import { setTimeout as sleep } from "node:timers/promises";
import { fixtureHash } from "./sync-fixtures.mjs";

const project = "grapho-test-" + randomUUID();
const image = project + ":local";
const override = `
services:
  grapho:
    image: ${image}
    restart: "no"
    ports: !override ["127.0.0.1::25265", "127.0.0.1::25266"]
    environment:
      GRAPHO_PASSWORD_HASH: \${FIXTURE_HASH}
  pc:
    image: ${image}
    network_mode: service:grapho
    read_only: true
    tmpfs: ["/tmp:uid=65534,gid=65534,mode=0700"]
    environment:
      GRAPHO_ADDR: "0.0.0.0:25266"
      GRAPHO_PASSWORD_HASH: \${FIXTURE_HASH}
    volumes: ["pc-data:/data", "pc-config:/config"]
volumes:
  grapho-data: {name: ${project}-data}
  grapho-config: {name: ${project}-config}
  pc-data: {}
  pc-config: {}
`;

function docker(args, input) {
  return execFileSync("docker", args, {
    cwd: path.join(import.meta.dirname, ".."), windowsHide: true, input, encoding: "utf8",
    env: { ...process.env, COMPOSE_DISABLE_ENV_FILE: "1", FIXTURE_HASH: fixtureHash },
    stdio: ["pipe", args.includes("build") ? "inherit" : "pipe", "inherit"],
  })?.trim();
}
const compose = (...args) => docker(["compose", "-p", project, "-f", "compose.yaml", "-f", "-", ...args], override);

// Check the actual merged model before creating or removing anything.
const config = JSON.parse(compose("config", "--format", "json"));
assert.deepEqual(Object.keys(config.services).sort(), ["grapho", "pc"]);
const mounts = new Set();
for (const service of Object.values(config.services)) {
  assert.equal(service.image, image);
  assert(service.read_only && service.tmpfs.some(mount => mount.startsWith("/tmp:")));
  // Compose may double dollar signs when printing the reusable YAML/JSON.
  assert(service.environment.GRAPHO_PASSWORD_HASH.replaceAll("$$", "$") === fixtureHash);
  assert.deepEqual(service.volumes.map(v => v.target).sort(), ["/config", "/data"]);
  for (const volume of service.volumes) {
    assert.equal(volume.type, "volume");
    const { name, external } = config.volumes[volume.source];
    assert(!external && name.startsWith(project));
    mounts.add(name);
  }
}
assert.equal(mounts.size, 4);
assert.equal(Object.keys(config.volumes).length, mounts.size);
assert.equal(config.services.grapho.ports.length, 2);
assert(config.services.grapho.ports.every(p => p.host_ip === "127.0.0.1" && !p.published));
console.log("PASS isolated Compose configuration");

async function until(label, check) {
  for (let i = 0; i < 120; i++) {
    if (await check()) return;
    await sleep(250);
  }
  throw Error("Timed out waiting for " + label);
}

async function connect(port) {
  const host = compose("port", "grapho", String(port));
  assert.match(host, /^127\.0\.0\.1:\d+$/);
  const base = "http://" + host;
  await until("startup", () => fetch(base + "/api/health").then(r => r.ok, () => false));
  assert.equal((await fetch(base + "/api/sync")).status, 401);
  // Simulate the proxy's forwarded scheme on management requests from the
  // Docker bridge. The actual peer requests use the shared loopback directly.
  const headers = { origin: "https://" + host, "x-forwarded-proto": "https", "content-type": "application/json" };
  const login = await fetch(base + "/api/session", {
    method: "POST", headers, body: JSON.stringify({ password: "fixture-password" }),
  });
  assert.equal(login.status, 204);
  headers.cookie = login.headers.get("set-cookie").split(";")[0];
  return async (route, data, method = data ? "POST" : "GET") => {
    const response = await fetch(base + "/api/" + route, {
      method, headers, body: JSON.stringify(data), redirect: "error", signal: AbortSignal.timeout(30000),
    });
    assert(response.ok, route + " returned " + response.status);
    if (route.endsWith("/export")) return Buffer.from(await response.arrayBuffer());
    if (response.status !== 204) return response.json();
  };
}

async function exercise() {
  const up = (...services) => compose("up", "-d", "--no-build", "--no-recreate", "--pull", "never", ...services);
  up();
  let pi = await connect(25265), pc = await connect(25266);
  const create = async api => (await api("storage/spaces", { name: "Fixture" })).spaces[0].id;
  const space = await create(pc);
  const doc = "documents/" + randomUUID();
  await pc(doc + "/draft?space=" + space, { title: "Test", content: "<p>First edit</p>" }, "PUT");
  const { code, instance } = await pi("sync/invite", { space: await create(pi) });
  const { status, review } = await pc("sync/preview", { space, code, endpoint: "http://127.0.0.1:25265" });
  assert.equal(status.remote_instance, instance);
  await pc("sync/confirm", { id: status.id, token: review.token });
  const synced = async () => {
    const [pair] = await pc("sync");
    return pair.last_success && !pair.pending && !pair.running && !pair.error;
  };
  await until("initial copy", synced);
  assert((await pi(doc)).content.includes("First edit"));
  const history = async api => (await api(doc + "/history")).entries.map(e => e.id);
  const first = await history(pc);
  assert(first.length);
  assert.deepEqual(await history(pi), first);
  console.log("PASS initial sync and history");

  // Removing both containers loses their writable layers and temporary files.
  // Start only the Pi, then make an edit before the PC comes back.
  compose("down");
  up("grapho");
  pi = await connect(25265);
  assert.equal((await pi("sync"))[0].instance, instance);
  const { file_revision } = await pi(doc);
  await pi(doc, { file_revision, content: "<p>Offline edit</p>" }, "PUT");
  up("pc");
  pc = await connect(25266);
  assert.equal((await pc("sync"))[0].instance, status.instance);
  await until("offline edit", async () => (await pc(doc)).content.includes("Offline edit") && await synced());
  assert.deepEqual(await history(pc), await history(pi));
  assert.deepEqual((await history(pc)).slice(1), first);
  for (const api of [pc, pi]) {
    const archive = await api("storage/spaces/" + space + "/export", {});
    assert(archive.includes("Offline edit") && !archive.includes(code));
  }
  console.log("PASS recreated containers, saved pairing, offline edit, history and export");
}

if (!process.argv.includes("--config-only")) {
  const endpoint = docker(["context", "inspect", "--format", "{{.Endpoints.docker.Host}}"]);
  assert.match(endpoint, /^(npipe|unix):/, "Run this check against a local Docker engine");
  docker(["version", "--format", "{{.Server.Version}}"]);
  console.log("Building", image);
  compose("build", "grapho");
  try {
    assert.equal(docker(["image", "inspect", "--format", "{{.Config.User}}", image]), "65534:65534");
    await exercise();
  } finally {
    compose("down", "--volumes");
    docker(["image", "rm", image]);
  }
}
