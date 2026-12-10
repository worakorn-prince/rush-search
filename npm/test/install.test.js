"use strict";

const assert = require("node:assert/strict");
const crypto = require("crypto");
const fs = require("fs");
const http = require("http");
const os = require("os");
const path = require("path");
const { spawn } = require("child_process");
const { test, after } = require("node:test");

const installer = require("../scripts/install.js");
const {
  ASSETS,
  parseSha256Sums,
  sha256File,
  hashesMatch,
  verifySha256File,
  releaseBaseUrl,
  buildReleaseUrls,
} = installer;

const pkg = require("../package.json");
const key = `${process.platform}-${process.arch}`;
const target = ASSETS[key];
const vendorDir = path.join(__dirname, "..", "vendor", key);
const dest = target ? path.join(vendorDir, target.file) : null;
const installerPath = path.join(__dirname, "..", "scripts", "install.js");

function sha256Hex(data) {
  return crypto.createHash("sha256").update(data).digest("hex");
}

// Integration tests all drive the real installer subprocess against the
// same vendor/ destination, so run them one at a time.
let queue = Promise.resolve();
function serialized(fn) {
  const run = queue.then(fn, fn);
  queue = run.then(
    () => undefined,
    () => undefined
  );
  return run;
}

function cleanDest() {
  if (!dest) {
    return;
  }
  try {
    fs.rmSync(dest, { force: true });
  } catch {
    /* ignore */
  }
  try {
    for (const name of fs.readdirSync(vendorDir)) {
      if (name.startsWith(".SHA256SUMS")) {
        fs.rmSync(path.join(vendorDir, name), { force: true });
      }
    }
  } catch {
    /* vendor dir may not exist */
  }
}

function cleanVendorDirsIfEmpty() {
  try {
    fs.rmdirSync(vendorDir);
  } catch {
    /* not empty or missing */
  }
  try {
    fs.rmdirSync(path.join(__dirname, "..", "vendor"));
  } catch {
    /* not empty or missing */
  }
}

after(() => {
  cleanDest();
  cleanVendorDirsIfEmpty();
});

function runInstaller(envOverrides = {}) {
  return new Promise((resolve, reject) => {
    const env = { ...process.env };
    delete env.RUSH_SEARCH_BINARY;
    delete env.RUSH_SEARCH_RELEASE_BASE_URL;
    for (const [name, value] of Object.entries(envOverrides)) {
      if (value === null) {
        delete env[name];
      } else {
        env[name] = value;
      }
    }
    const child = spawn(process.execPath, [installerPath], {
      env,
      stdio: ["ignore", "pipe", "pipe"],
    });
    let stdout = "";
    let stderr = "";
    child.stdout.on("data", (chunk) => {
      stdout += chunk;
    });
    child.stderr.on("data", (chunk) => {
      stderr += chunk;
    });
    child.on("error", reject);
    child.on("close", (code) => resolve({ code, stdout, stderr }));
  });
}

function startReleaseServer({ assetBody = null, sumsBody = null, assetStatus = 200, sumsStatus = 200 } = {}) {
  return new Promise((resolve, reject) => {
    const server = http.createServer((req, res) => {
      const urlPath = (req.url || "").split("?")[0];
      if (urlPath.endsWith("/SHA256SUMS.txt")) {
        res.writeHead(sumsStatus, { "content-type": "text/plain" });
        res.end(sumsStatus === 200 ? sumsBody : "not found");
        return;
      }
      if (target && urlPath.endsWith(`/${target.asset}`)) {
        res.writeHead(assetStatus, { "content-type": "application/octet-stream" });
        res.end(assetStatus === 200 ? assetBody : "not found");
        return;
      }
      res.writeHead(404);
      res.end("not found");
    });
    server.on("error", reject);
    server.listen(0, "127.0.0.1", () => {
      const { port } = server.address();
      resolve({
        server,
        baseUrl: `http://127.0.0.1:${port}`,
        close: () =>
          new Promise((resolveClose, rejectClose) => {
            if (typeof server.closeAllConnections === "function") {
              server.closeAllConnections();
            }
            server.close((err) => (err ? rejectClose(err) : resolveClose()));
          }),
      });
    });
  });
}

test("parseSha256Sums finds the asset entry, case-insensitively", () => {
  const hash = sha256Hex("payload");
  const text = [
    `${sha256Hex("other")}  rush-search-linux-x64`,
    `${hash.toUpperCase()}  rush-search-windows-x64.exe`,
    "",
  ].join("\n");
  assert.equal(parseSha256Sums(text, "rush-search-windows-x64.exe"), hash);
});

test("parseSha256Sums handles CRLF, binary marker and ./ prefix", () => {
  const hash = sha256Hex("payload");
  const text = `${hash} *rush-search.exe\r\n${hash}  ./rush-search\r\n`;
  assert.equal(parseSha256Sums(text, "rush-search.exe"), hash);
  assert.equal(parseSha256Sums(text, "rush-search"), hash);
});

test("parseSha256Sums returns null when the asset entry is missing", () => {
  const text = `${sha256Hex("other")}  some-other-file\nnot a valid line\n`;
  assert.equal(parseSha256Sums(text, "rush-search.exe"), null);
  assert.equal(parseSha256Sums("", "rush-search.exe"), null);
  assert.equal(parseSha256Sums(null, "rush-search.exe"), null);
});

test("sha256File computes the SHA-256 of a file", async () => {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), "rush-search-install-test-"));
  try {
    const file = path.join(dir, "payload.bin");
    fs.writeFileSync(file, "abc");
    assert.equal(await sha256File(file), sha256Hex("abc"));
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
});

test("hashesMatch compares case-insensitively and rejects mismatches", () => {
  const hash = sha256Hex("payload");
  assert.equal(hashesMatch(hash, hash.toUpperCase()), true);
  assert.equal(hashesMatch(hash, sha256Hex("other")), false);
  assert.equal(hashesMatch("", ""), false);
  assert.equal(hashesMatch(null, hash), false);
});

test("verifySha256File passes on match and rejects on mismatch or missing entry", async () => {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), "rush-search-install-test-"));
  try {
    const file = path.join(dir, "rush-search.exe");
    const body = Buffer.from("fake binary body\n");
    fs.writeFileSync(file, body);
    const goodSums = `${sha256Hex(body).toUpperCase()}  rush-search.exe\n`;
    assert.equal(await verifySha256File(file, goodSums, "rush-search.exe"), sha256Hex(body));
    await assert.rejects(
      verifySha256File(file, `${sha256Hex("different")}  rush-search.exe\n`, "rush-search.exe"),
      /checksum mismatch/
    );
    await assert.rejects(
      verifySha256File(file, `${sha256Hex(body)}  other-file\n`, "rush-search.exe"),
      /no entry/
    );
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
});

test("releaseBaseUrl defaults to GitHub Releases and honours the env override", () => {
  const original = process.env.RUSH_SEARCH_RELEASE_BASE_URL;
  try {
    delete process.env.RUSH_SEARCH_RELEASE_BASE_URL;
    assert.equal(
      releaseBaseUrl(pkg.version),
      `https://github.com/worakorn-prince/rush-search/releases/download/v${pkg.version}`
    );

    process.env.RUSH_SEARCH_RELEASE_BASE_URL = "http://127.0.0.1:1234/";
    assert.equal(releaseBaseUrl(pkg.version), `http://127.0.0.1:1234/v${pkg.version}`);

    process.env.RUSH_SEARCH_RELEASE_BASE_URL = `http://127.0.0.1:1234/v${pkg.version}`;
    assert.equal(releaseBaseUrl(pkg.version), `http://127.0.0.1:1234/v${pkg.version}`);

    process.env.RUSH_SEARCH_RELEASE_BASE_URL = "http://127.0.0.1:1234/releases";
    assert.equal(
      releaseBaseUrl(pkg.version),
      `http://127.0.0.1:1234/releases/download/v${pkg.version}`
    );

    const urls = buildReleaseUrls(pkg.version, "rush-search-windows-x64.exe");
    assert.equal(
      urls.assetUrl,
      `http://127.0.0.1:1234/releases/download/v${pkg.version}/rush-search-windows-x64.exe`
    );
    assert.equal(
      urls.sumsUrl,
      `http://127.0.0.1:1234/releases/download/v${pkg.version}/SHA256SUMS.txt`
    );
  } finally {
    if (original === undefined) {
      delete process.env.RUSH_SEARCH_RELEASE_BASE_URL;
    } else {
      process.env.RUSH_SEARCH_RELEASE_BASE_URL = original;
    }
  }
});

test("ASSETS maps darwin-x64 to the macOS Intel asset rush-search-macos-x64", () => {
  assert.deepEqual(ASSETS["darwin-x64"], {
    asset: "rush-search-macos-x64",
    file: "rush-search",
  });
  assert.deepEqual(ASSETS["darwin-arm64"], {
    asset: "rush-search-macos-arm64",
    file: "rush-search",
  });
  assert.deepEqual(ASSETS["win32-x64"], {
    asset: "rush-search-windows-x64.exe",
    file: "rush-search.exe",
  });
  assert.deepEqual(ASSETS["linux-x64"], {
    asset: "rush-search-linux-x64",
    file: "rush-search",
  });
});

test("buildReleaseUrls builds the rush-search-macos-x64 download URLs", () => {
  const original = process.env.RUSH_SEARCH_RELEASE_BASE_URL;
  try {
    delete process.env.RUSH_SEARCH_RELEASE_BASE_URL;
    const urls = buildReleaseUrls(pkg.version, ASSETS["darwin-x64"].asset);
    assert.equal(
      urls.assetUrl,
      `https://github.com/worakorn-prince/rush-search/releases/download/v${pkg.version}/rush-search-macos-x64`
    );
    assert.equal(
      urls.sumsUrl,
      `https://github.com/worakorn-prince/rush-search/releases/download/v${pkg.version}/SHA256SUMS.txt`
    );
  } finally {
    if (original === undefined) {
      delete process.env.RUSH_SEARCH_RELEASE_BASE_URL;
    } else {
      process.env.RUSH_SEARCH_RELEASE_BASE_URL = original;
    }
  }
});

test("checksum lookup finds the rush-search-macos-x64 entry in SHA256SUMS.txt", async () => {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), "rush-search-install-test-"));
  try {
    const file = path.join(dir, "rush-search-macos-x64");
    const body = Buffer.from("fake rush-search macOS Intel binary\n");
    fs.writeFileSync(file, body);
    const sums = [
      `${sha256Hex("windows")}  rush-search-windows-x64.exe`,
      `${sha256Hex("linux")}  rush-search-linux-x64`,
      `${sha256Hex("arm64")}  rush-search-macos-arm64`,
      `${sha256Hex(body).toUpperCase()}  rush-search-macos-x64`,
      "",
    ].join("\n");
    assert.equal(parseSha256Sums(sums, "rush-search-macos-x64"), sha256Hex(body));
    assert.equal(await verifySha256File(file, sums, "rush-search-macos-x64"), sha256Hex(body));
    const withoutMacosX64 = sums.replace(
      "  rush-search-macos-x64\n",
      "  rush-search-macos-x64-old\n"
    );
    await assert.rejects(
      verifySha256File(file, withoutMacosX64, "rush-search-macos-x64"),
      /no entry/
    );
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
});

function integrationTest(name, fn) {
  test(name, async (t) => {
    if (!target) {
      t.skip(`no prebuilt asset published for ${key}`);
      return;
    }
    await serialized(async () => {
      cleanDest();
      try {
        await fn();
      } finally {
        cleanDest();
        cleanVendorDirsIfEmpty();
      }
    });
  });
}

integrationTest("matching checksum: install succeeds and the file is kept", async () => {
  const body = Buffer.from("fake rush-search binary for the checksum-match test\n");
  const sums = `${sha256Hex(body).toUpperCase()}  ${target.asset}\n`;
  const release = await startReleaseServer({ assetBody: body, sumsBody: sums });
  try {
    const result = await runInstaller({ RUSH_SEARCH_RELEASE_BASE_URL: release.baseUrl });
    assert.equal(result.code, 0, `stdout:\n${result.stdout}\nstderr:\n${result.stderr}`);
    assert.match(result.stdout, /SHA-256 checksum verified/);
    assert.equal(fs.existsSync(dest), true);
    assert.deepEqual(fs.readFileSync(dest), body);
  } finally {
    await release.close();
  }
});

integrationTest("mismatched checksum: install exits 1 and the file is deleted", async () => {
  const body = Buffer.from("fake rush-search binary for the checksum-mismatch test\n");
  const sums = `${sha256Hex("a completely different file")}  ${target.asset}\n`;
  const release = await startReleaseServer({ assetBody: body, sumsBody: sums });
  try {
    const result = await runInstaller({ RUSH_SEARCH_RELEASE_BASE_URL: release.baseUrl });
    assert.equal(result.code, 1, `stdout:\n${result.stdout}\nstderr:\n${result.stderr}`);
    assert.match(result.stderr, /checksum mismatch/);
    assert.equal(fs.existsSync(dest), false);
  } finally {
    await release.close();
  }
});

integrationTest("missing asset entry in SHA256SUMS.txt: exits 1 and the file is deleted", async () => {
  const body = Buffer.from("fake rush-search binary for the missing-entry test\n");
  const sums = `${sha256Hex(body)}  some-other-asset\n`;
  const release = await startReleaseServer({ assetBody: body, sumsBody: sums });
  try {
    const result = await runInstaller({ RUSH_SEARCH_RELEASE_BASE_URL: release.baseUrl });
    assert.equal(result.code, 1, `stdout:\n${result.stdout}\nstderr:\n${result.stderr}`);
    assert.match(result.stderr, /no entry/);
    assert.equal(fs.existsSync(dest), false);
  } finally {
    await release.close();
  }
});

integrationTest("SHA256SUMS.txt cannot be downloaded: exits 1 and the file is deleted", async () => {
  const body = Buffer.from("fake rush-search binary for the missing-sums test\n");
  const release = await startReleaseServer({ assetBody: body, sumsStatus: 404 });
  try {
    const result = await runInstaller({ RUSH_SEARCH_RELEASE_BASE_URL: release.baseUrl });
    assert.equal(result.code, 1, `stdout:\n${result.stdout}\nstderr:\n${result.stderr}`);
    assert.match(result.stderr, /checksum verification failed/);
    assert.equal(fs.existsSync(dest), false);
  } finally {
    await release.close();
  }
});

integrationTest("asset cannot be downloaded at all: warns with alternatives and exits 0", async () => {
  const release = await startReleaseServer({ assetStatus: 404, sumsStatus: 404 });
  try {
    const result = await runInstaller({ RUSH_SEARCH_RELEASE_BASE_URL: release.baseUrl });
    assert.equal(result.code, 0, `stdout:\n${result.stdout}\nstderr:\n${result.stderr}`);
    assert.match(result.stderr, /failed to download/);
    assert.match(result.stderr, /GitHub Releases/);
    assert.equal(fs.existsSync(dest), false);
  } finally {
    await release.close();
  }
});

integrationTest("local-copy mode skips checksum verification and copies the binary", async () => {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), "rush-search-install-test-"));
  try {
    const localBinary = path.join(dir, "my-rush-search.exe");
    const body = Buffer.from("local binary content, never hashed\n");
    fs.writeFileSync(localBinary, body);
    const result = await runInstaller({ RUSH_SEARCH_BINARY: localBinary });
    assert.equal(result.code, 0, `stdout:\n${result.stdout}\nstderr:\n${result.stderr}`);
    assert.match(result.stdout, /skipped in local mode/);
    assert.equal(fs.existsSync(dest), true);
    assert.deepEqual(fs.readFileSync(dest), body);
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
});
