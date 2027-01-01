// Run via verify-web-rtc.py. Instrument only the test browser, on the isolated desktop.
const { chromium } = require("playwright");
const { execFileSync } = require("node:child_process");
const assert = require("node:assert/strict");
const password = require("node:fs").readFileSync(0, "utf8");
const [url, mode] = process.argv.slice(2);

(async () => {
  const browser = await chromium.launch({ executablePath: process.env.CHROME || "/usr/bin/google-chrome" });
  const page = await browser.newPage();
  const errors = [];
  page.on("pageerror", error => errors.push(error.message));
  try {
    const stun = process.env.LRC_TEST_STUN;
    if (stun) {
      // Custom directories intentionally do not use a public STUN by default.
      await page.route("**/api/info", async route => {
        const response = await route.fetch();
        await route.fulfill({ response, json: { ...await response.json(), rtcStun: stun } });
      });
    }
    await page.addInitScript(mode => {
      window.counts = { wsBytes: 0, attempts: 0, rtcBytes: 0, candidates: [] };
      const OriginalWS = window.WebSocket;
      window.WebSocket = class extends OriginalWS {
        constructor(...args) {
          super(...args);
          this.addEventListener("message", event => {
            const {data} = event;
            if (typeof data === "string") return;
            window.counts.wsBytes += data.byteLength;
            // Suppress only video until the Web client actually asks for a
            // full frame. Pongs, ACKs and cursor updates remain live.
            if (window.freeze && new Uint8Array(data)[4] === 0x10) {
              window.suppressed++;
              event.stopImmediatePropagation();
            }
          });
        }
        send(data) {
          if (window.freeze && data[4] === 0x30) window.freeze = false;
          return super.send(data);
        }
      };
      const create = RTCPeerConnection.prototype.createDataChannel;
      RTCPeerConnection.prototype.createDataChannel = function(...args) {
        window.counts.attempts++;
        this.addEventListener("icecandidate", ({candidate}) => {
          if (candidate) window.counts.candidates.push(candidate.type);
        });
        const dc = create.apply(this, args);
        dc.addEventListener("message", ({data}) => {
          if (typeof data !== "string") window.counts.rtcBytes += data.byteLength;
        });
        window.dropDirect = () => dc.close();
        return dc;
      };
      if (mode === "broken") {
        RTCPeerConnection.prototype.setRemoteDescription = () => Promise.reject(new Error("test failure"));
      } else if (mode === "local_timeout" || mode === "retry") {
        // Leave ICE unconnected on the first attempt, or on both attempts.
        const apply = RTCPeerConnection.prototype.setRemoteDescription;
        RTCPeerConnection.prototype.setRemoteDescription = function(...args) {
          if (mode === "local_timeout" || window.counts.attempts === 1) return Promise.resolve();
          return apply.apply(this, args);
        };
      }
    }, mode);
    await page.goto(url);
    await page.fill("#account", "test");
    await page.fill("#password", password);
    await page.press("#password", "Enter");
    await page.click("#deviceList button");
    const waitFor = path => page.waitForFunction(expected => {
      const s = window.__lrcWeb.snapshot();
      return s.phase === "connected" && s.path === expected && s.stats.frames > 0 && s.stats.rtt !== null;
    }, path, { timeout: 16000 });
    await waitFor(({direct:"webrtc", retry:"webrtc", drop:"webrtc", local_drop:"webrtc", local_timeout:"local_tcp",
      broken:"direct_udp", legacy:"relay_udp"})[mode]);
    if (mode === "direct") {
      // Stay idle across account refresh and the helper's 12s read deadline.
      await page.waitForTimeout(13500);
      await waitFor("webrtc");
    }
    const counts = await page.evaluate(() => window.counts);
    assert.equal(counts.attempts, ["retry", "local_timeout"].includes(mode) ? 2 : 1);
    if (stun) assert.ok(counts.candidates.includes("srflx"), JSON.stringify(counts.candidates));
    if (["direct", "retry", "drop", "local_drop"].includes(mode)) {
      assert.equal(counts.wsBytes, 0);
      assert.ok(counts.rtcBytes > 0);
    } else {
      assert.ok(counts.wsBytes > 0);
    }
    if (mode === "drop" || mode === "local_drop") {
      await page.evaluate(() => window.dropDirect());
      await waitFor(mode === "local_drop" ? "local_tcp" : "direct_udp");
    }
    if (mode.startsWith("local_")) {
      assert.equal(await page.textContent("#statsPath"), "网关本机 TCP");
      assert.ok(await page.evaluate(() => window.counts.wsBytes > 0));
    }
    const getPixel = () => page.evaluate(() => Array.from(document.querySelector("#screen")
      .getContext("2d").getImageData(25, 25, 1, 1).data).slice(0, 3));
    const [r,g,b] = await getPixel();
    assert.ok(Math.abs(r-21)+Math.abs(g-126)+Math.abs(b-166) < 20, [r,g,b].join());
    const box = await page.locator("#screen").boundingBox();
    const click = () => page.mouse.click(box.x + box.width / 4, box.y + box.height / 4);
    const waitPixel = red => page.waitForFunction(expected => {
      const ctx = document.querySelector("#screen").getContext("2d");
      return Math.abs(ctx.getImageData(25, 25, 1, 1).data[0] - expected) < 10;
    }, red, { timeout: 6000 });
    const snapshot = () => page.evaluate(() => window.__lrcWeb.snapshot());
    const before = await snapshot();
    for (const red of [187, 21, 187]) {
      await click();
      await waitPixel(red);
    }
    await page.waitForFunction(() => window.__lrcWeb.snapshot().stats.fps > 0);
    const after = await snapshot();
    assert.ok(after.stats.frames >= before.stats.frames + 3);
    assert.equal(after.stats.decodeErrors, 0);
    const pos = execFileSync("xdotool", ["getmouselocation", "--shell"], { encoding:"utf8" });
    const [x,y] = [...pos.matchAll(/^[XY]=(\d+)/gm)].map(m => Number(m[1]));
    assert.ok(Math.abs(x-after.remoteW/4) <= 2 && Math.abs(y-after.remoteH/4) <= 2, pos);
    if (mode === "legacy") {
      assert.deepEqual([after.remoteW, after.remoteH], [1920, 1080]);
      assert.equal(after.stats.fullRequests, 0);
      await page.evaluate(() => { window.freeze = true; window.suppressed = 0; });
      await click();
      await waitPixel(21);
      const recovered = await snapshot();
      assert.ok(await page.evaluate(() => window.suppressed > 0 && !window.freeze));
      assert.equal(recovered.stats.fullRequests, 1);
      assert.equal(recovered.stats.fullFrames, after.stats.fullFrames + 1);
      await page.waitForTimeout(2000);
      assert.equal((await snapshot()).stats.fullRequests, 1);
      console.log("recovered lost update");
    }
    if (mode === "legacy" || mode === "direct") {
      const prev = await snapshot();
      await page.click("#refreshScreen");
      await page.waitForFunction(n => window.__lrcWeb.snapshot().stats.fullFrames > n,
        prev.stats.fullFrames, { timeout: 5000 });
      assert.equal((await snapshot()).stats.fullRequests, prev.stats.fullRequests + 1);
      await waitPixel(mode === "legacy" ? 21 : 187);
      console.log("manual refresh OK");
    }
    const idleSeconds = Number(process.env.LRC_TEST_IDLE_SECONDS || 0);
    if (idleSeconds > 0) {
      // A background tab can stop executing JS entirely. Keep the native
      // browser networking stack running and verify the same desktop survives.
      const cdp = await page.context().newCDPSession(page);
      await cdp.send("Debugger.enable");
      const visible = await snapshot();
      await page.evaluate(() => {
        Object.defineProperty(document, "hidden", { configurable: true, value: true });
        document.dispatchEvent(new Event("visibilitychange"));
      });
      const paused = new Promise(resolve => cdp.once("Debugger.paused", resolve));
      await cdp.send("Debugger.pause");
      await paused;
      console.log("suspended JS", mode);
      try {
        await new Promise(resolve => setTimeout(resolve, idleSeconds * 1000));
      } finally {
        await cdp.send("Debugger.resume");
        await cdp.detach();
      }
      await page.evaluate(() => {
        delete document.hidden;
        document.dispatchEvent(new Event("visibilitychange"));
      });
      await page.waitForFunction(n => window.__lrcWeb.snapshot().stats.fullFrames > n,
        visible.stats.fullFrames, { timeout: 5000 });
      const resumed = await snapshot();
      assert.equal(resumed.path, visible.path);
      assert.equal(resumed.phase, "connected");
      assert.equal(resumed.targetFps, visible.targetFps);
      await click();
      await waitPixel(mode === "legacy" ? 187 : 21);
      console.log("resumed", resumed.path, idleSeconds, "seconds, input OK");
    }
    console.log(mode, counts, "pixel", r,g,b, "pointer", x,y, "frames", after.stats.frames);
    await page.click("#disconnectBtn");
    await page.waitForSelector("#devicesView", { state: "visible" });
    await page.click("#logoutBtn");
    await page.waitForTimeout(350);
    assert.deepEqual(errors, []);
  } catch (e) {
    console.error(await page.evaluate(() => {
      const {phase,path,stats} = window.__lrcWeb.snapshot();
      return {phase,path,stats,counts:window.counts, message:document.querySelector("#deviceMessage").textContent};
    }), errors);
    throw e;
  } finally {
    await browser.close();
  }
})().catch(e => { console.error(e); process.exitCode = 1; });
