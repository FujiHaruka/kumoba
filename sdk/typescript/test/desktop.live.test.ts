import { writeFileSync } from "node:fs";
import { describe, expect, it } from "vitest";
import { Kumoba } from "../src/index.js";
import { createDecoder } from "../src/view/decoder.js";

const live = process.env.KUMOBA_DESKTOP_LIVE === "1";

async function firstFrame(base: string, search = "") {
  const codec = await createDecoder();
  const url = new URL(`stream${search}`, base);
  url.protocol = "ws:";
  const socket = new WebSocket(url);
  socket.binaryType = "arraybuffer";
  try {
    return await new Promise<{ width: number; height: number; colours: number; watch: boolean }>(
      (resolve, reject) => {
        const timer = setTimeout(() => reject(new Error("the stream sent no frame")), 30_000);
        let size = { width: 0, height: 0 };
        let watch = false;
        socket.onerror = () => reject(new Error("the stream did not open"));
        socket.onmessage = (event) => {
          const view = new DataView(event.data as ArrayBuffer);
          if (view.getUint8(0) === 1) {
            size = { width: view.getUint16(1, true), height: view.getUint16(3, true) };
            watch = (view.getUint8(7) & 2) !== 0;
            if (!codec.kv_open(size.width, size.height)) reject(new Error("unsupported size"));
            return;
          }
          if (view.getUint8(0) !== 2) return;
          clearTimeout(timer);
          const data = new Uint8Array(event.data as ArrayBuffer, 13);
          new Uint8Array(codec.memory.buffer, codec.kv_input(data.byteLength)).set(data);
          if (!codec.kv_decode()) return reject(new Error("the first frame did not decode"));
          const pixels = new Uint32Array(
            codec.memory.buffer,
            codec.kv_pixels(),
            size.width * size.height
          );
          resolve({ ...size, colours: new Set(pixels).size, watch });
        };
      }
    );
  } finally {
    socket.close();
  }
}

describe.skipIf(!live)("default image desktop", () => {
  it("boots the default image, starts the desktop and takes a screenshot", async () => {
    const kumoba = Kumoba.fromEnv();
    await using sandbox = await kumoba.create({
      image: "default",
      cpu: 2,
      memoryMib: 2048,
      user: "kumoba",
    });

    const tools = await sandbox.run(
      "python3 --version && node --version && chromium --version && id -un"
    );
    expect(tools.ok, tools.stderr).toBe(true);
    expect(tools.stdout).toMatch(/Python 3/);
    expect(tools.stdout).toMatch(/\nv\d+\./);
    expect(tools.stdout).toMatch(/Chromium/);
    expect(tools.stdout.trim().endsWith("kumoba")).toBe(true);

    const started = await sandbox.desktop.start();
    expect(started).toMatchObject({
      xvfb: true,
      xfce4: true,
      x11vnc: true,
      novnc: true,
      view: true,
    });
    expect(await sandbox.desktop.display()).toEqual({ width: 1024, height: 768 });

    await sandbox.run("setsid xfce4-terminal >/dev/null 2>&1 &", { env: { DISPLAY: ":0" } });
    await sandbox.run("sleep 2");
    await sandbox.desktop.type("echo kumoba-desktop-ok\n");
    await sandbox.run("sleep 1");

    const png = await sandbox.desktop.screenshot({ cursor: true });
    expect([...png.subarray(0, 4)]).toEqual([0x89, 0x50, 0x4e, 0x47]);
    if (process.env.KUMOBA_SCREENSHOT) writeFileSync(process.env.KUMOBA_SCREENSHOT, png);

    const jpeg = await sandbox.desktop.screenshot({ format: "jpeg", scale: 0.5, quality: 60 });
    expect(jpeg.length).toBeGreaterThan(0);
    expect(jpeg.length).toBeLessThan(png.length);

    await sandbox.desktop.click(10, 10);
    expect(await sandbox.desktop.position()).toEqual({ x: 10, y: 10 });

    const tree = await sandbox.desktop.accessibilityTree({ maxDepth: 3 });
    expect(tree.root).not.toBeNull();

    const vnc = await sandbox.desktop.liveView({ ttlSeconds: 60, viewer: "vnc" });
    expect(vnc.path).toMatch(/^\/v1\/preview\//);
    expect(vnc.viewer).toBe("vnc");

    const view = await sandbox.desktop.liveView({ ttlSeconds: 60 });
    expect(view.viewer).toBe("stream");
    expect(view.url, "the daemon needs a preview listener").not.toBeNull();
    const base = view.url ?? "";
    expect(await (await fetch(base)).text()).toContain("viewer.js");
    const frame = await firstFrame(base);
    expect(frame).toMatchObject({ width: 1024, height: 768, watch: false });
    expect(frame.colours).toBeGreaterThan(8);

    const watching = await sandbox.desktop.liveView({ ttlSeconds: 60, watchOnly: true });
    expect(watching.viewer).toBe("stream");
    expect(watching.path).not.toBe(view.path);
    const watched = watching.url ?? "";
    expect(await (await fetch(watched)).text()).toContain("viewer.js");
    expect(await firstFrame(watched)).toMatchObject({ width: 1024, watch: true });
    expect(await firstFrame(watched, "?token=guess")).toMatchObject({ watch: true });
    expect(await firstFrame(base)).toMatchObject({ width: 1024, watch: false });
    const again = await sandbox.desktop.liveView({ ttlSeconds: 60 });
    expect(await firstFrame(again.url ?? "")).toMatchObject({ watch: false });
  }, 600_000);
});
