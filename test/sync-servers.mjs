// Protected, disposable servers. Each restart keeps the same data, settings and port.
import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { once } from "node:events";
import { copyFile, mkdir, mkdtemp, readFile, rm } from "node:fs/promises";
import http from "node:http";
import os from "node:os";
import path from "node:path";
import { buffer } from "node:stream/consumers";
import { setTimeout as sleep } from "node:timers/promises";
import { fixtureHash, stop } from "./sync-fixtures.mjs";

const built = path.resolve(process.env.GRAPHO_BIN || path.join(import.meta.dirname,
  "../target/debug", process.platform === "win32" ? "grapho.exe" : "grapho"));
export const doc = id => "/api/documents/" + id;
export const index = async dir => JSON.parse(await readFile(path.join(dir, "metadata.json"), "utf8"));

export async function until(description, check, timeout = 60000) {
  const end = Date.now() + timeout;
  while (Date.now() < end) {
    const result = await check();
    if (result) return result;
    await sleep(100);
  }
  throw Error("Timed out waiting for " + description);
}

export async function loopback(server) {
  server.listen(0, "127.0.0.1");
  await once(server, "listening");
  return "http://127.0.0.1:" + server.address().port;
}

async function instance(label, root, binary) {
  const dir = path.join(root, label);
  const data = path.join(dir, "library");
  const backup = path.join(dir, "backup");
  const config = path.join(dir, "config");
  await mkdir(config, { recursive: true });
  const listener = http.createServer();
  const origin = await loopback(listener);
  await new Promise(resolve => listener.close(resolve));
  const env = {
    ...process.env, GRAPHO_ADDR: new URL(origin).host, GRAPHO_DATA_DIR: data,
    HOME: config, USERPROFILE: config, XDG_CONFIG_HOME: config, XDG_DATA_HOME: config, APPDATA: config, LOCALAPPDATA: config,
    TMPDIR: dir, TEMP: dir, TMP: dir,
    GRAPHO_PASSWORD_HASH: fixtureHash,
  };
  delete env.GRAPHO_PASSWORD_HASH_FILE;
  let child, cookie;
  async function start() {
    child = spawn(binary, [], { env, cwd: dir, windowsHide: true, stdio: ["ignore", "ignore", "inherit"] });
    await until(label + " startup", async () => {
      if (child.exitCode !== null) throw Error(label + " failed to start");
      return fetch(origin + "/api/health").then(r => r.ok, () => false);
    }, 10000);
    assert.equal((await fetch(origin + "/api/sync")).status, 401);
    const login = await fetch(origin + "/api/session", {
      method: "POST", headers: { origin, "content-type": "application/json" },
      body: JSON.stringify({ password: "fixture-password" }),
    });
    assert.equal(login.status, 204);
    cookie = login.headers.get("set-cookie").split(";")[0];
  }
  async function api(route, method = "GET", data, headers = {}) {
    const response = await fetch(origin + route, {
      method, headers: { origin, cookie, "content-type": "application/json", ...headers },
      body: JSON.stringify(data), redirect: "error", signal: AbortSignal.timeout(90000),
    });
    if (!response.ok) {
      const { error } = await response.json().catch(() => ({}));
      throw Error([label, route, response.status, error].join(" "));
    }
    if (route.endsWith("/export")) return buffer(response.body);
    if (response.status !== 204) return response.json();
  }
  async function addSpace(name, folder) {
    const { spaces } = await api("/api/storage/spaces", "POST", { name, folder });
    return spaces.find(s => s.name === name).id;
  }
  async function edit(id, content) {
    const { file_revision } = await api(doc(id));
    const started = performance.now();
    await api(doc(id), "PUT", { file_revision, content: "<p>" + content + "</p>" });
    return performance.now() - started;
  }
  return {
    api, origin, data, backup, config, start, stop: () => stop(child), addSpace, edit,
    sync: (action, data) => api("/api/sync/" + action, "POST", data),
    status: async id => (await api("/api/sync")).find(pair => !id || pair.id === id),
    history: async id => (await api(doc(id) + "/history")).entries,
    create: (space, id, title, content) => api(doc(id) + "/draft?space=" + space,
      "PUT", { title, content: "<p>" + content + "</p>" }),
    text: async id => (await api(doc(id))).content,
  };
}

export async function serverPair(exercise) {
  const root = await mkdtemp(path.join(os.tmpdir(), "grapho-sync-"));
  const binary = process.platform === "win32" ? path.join(root, "grapho.exe") : built;
  let pc, pi;
  try {
    // Keep the Windows build output unlocked during fault/restart checks.
    if (binary !== built) await copyFile(built, binary);
    pc = await instance("PC", root, binary);
    await pc.start();
    pi = await instance("Pi", root, binary);
    await pi.start();
    await exercise(pc, pi, root);
  } finally {
    await Promise.all([pc?.stop(), pi?.stop()]);
    await rm(root, { recursive: true, force: true, maxRetries: 5 });
  }
}
