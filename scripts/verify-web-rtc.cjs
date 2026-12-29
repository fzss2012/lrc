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
          this.addEventListener("message", ({data}) => {
            if (typeof data !== "string") window.counts.wsBytes += data.byteLength;
          });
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
    await page.mouse.click(box.x + box.width / 4, box.y + box.height / 4);
    await page.waitForTimeout(350);
    const pos = execFileSync("xdotool", ["getmouselocation", "--shell"], { encoding:"utf8" });
    const [x,y] = [...pos.matchAll(/^[XY]=(\d+)/gm)].map(m => Number(m[1]));
    assert.ok(Math.abs(x-200) <= 2 && Math.abs(y-150) <= 2, pos);
    console.log(mode, counts, "pixel", r,g,b, "pointer", x,y);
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
