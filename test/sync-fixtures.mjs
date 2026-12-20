import { randomBytes } from "node:crypto";
import { once } from "node:events";
import { crc32, deflateSync } from "node:zlib";

// Password for the disposable servers is "fixture-password".
export const fixtureHash = "$argon2id$v=19$m=19456,t=2,p=1$aGlzdG9yeS1maXh0dXJl$2HEWZojMYwhYnDqxR/kXh+1UVM0Qchz09ehNE2CQr+c";

export function bitmap(width, height) {
  function int(n) { const b = Buffer.alloc(4); b.writeUInt32BE(n); return b; }
  function chunk(name, bytes) {
    const data = Buffer.concat([Buffer.from(name), bytes]);
    return Buffer.concat([int(bytes.length), data, int(crc32(data))]);
  }
  const pixels = randomBytes((width * 4 + 1) * height);
  for (let y = 0; y < height; y++) pixels[y * (width * 4 + 1)] = 0;
  return Buffer.concat([Buffer.from("89504e470d0a1a0a", "hex"),
    chunk("IHDR", Buffer.concat([int(width), int(height), Buffer.from([8,6,0,0,0])])),
    chunk("IDAT", deflateSync(pixels)), chunk("IEND", Buffer.alloc(0))]);
}

export async function stop(child) {
  if (!child || child.exitCode !== null || child.signalCode !== null) return;
  const exit = once(child, "exit");
  child.kill();
  await exit;
}
