#!/usr/bin/env node
"use strict";

const crypto = require("crypto");
const fs = require("fs");
const http = require("http");
const https = require("https");
const path = require("path");

const REPO = "worakorn-prince/rush-search";
const RELEASES_URL = `https://github.com/${REPO}/releases`;

const ASSETS = {
  "win32-x64": { asset: "rush-search-windows-x64.exe", file: "rush-search.exe" },
  "linux-x64": { asset: "rush-search-linux-x64", file: "rush-search" },
  "darwin-arm64": { asset: "rush-search-macos-arm64", file: "rush-search" },
  "darwin-x64": { asset: "rush-search-macos-x64", file: "rush-search" },
};

function warnAlternatives(message) {
  console.warn(`rush-search install: ${message}`);
  console.warn("The npm package itself installed fine; only the prebuilt binary is missing.");
  console.warn("You can get the binary another way:");
  console.warn(`  - GitHub Releases: ${RELEASES_URL} (pick the asset for your platform, verify with SHA256SUMS.txt)`);
  console.warn("  - crates.io:       cargo install rush-search");
  console.warn("  - From source:     clone https://github.com/worakorn-prince/rush-search and run cargo build --release");
  console.warn("Then either put the binary on your PATH or set RUSH_SEARCH_BINARY to its full path.");
}

function releaseBaseUrl(version) {
  const override = (process.env.RUSH_SEARCH_RELEASE_BASE_URL || "").trim().replace(/\/+$/, "");
  if (!override) {
    return `https://github.com/${REPO}/releases/download/v${version}`;
  }
  if (override.endsWith(`/v${version}`)) {
    return override;
  }
  if (override.endsWith("/releases")) {
    return `${override}/download/v${version}`;
  }
  return `${override}/v${version}`;
}

function buildReleaseUrls(version, asset) {
  const baseUrl = releaseBaseUrl(version);
  return {
    baseUrl,
    assetUrl: `${baseUrl}/${asset}`,
    sumsUrl: `${baseUrl}/SHA256SUMS.txt`,
  };
}

function parseSha256Sums(text, filename) {
  if (typeof text !== "string" || !filename) {
    return null;
  }
  for (const rawLine of text.split(/\r?\n/)) {
    const line = rawLine.trim();
    if (!line || line.startsWith("#")) {
      continue;
    }
    const match = line.match(/^([0-9a-fA-F]{64})[ \t]+\*?(.+)$/);
    if (!match) {
      continue;
    }
    let name = match[2].trim();
    if (name.startsWith("./")) {
      name = name.slice(2);
    }
    if (name === filename) {
      return match[1].toLowerCase();
    }
  }
  return null;
}

function sha256File(filePath) {
  return new Promise((resolve, reject) => {
    const hash = crypto.createHash("sha256");
    const stream = fs.createReadStream(filePath);
    stream.on("data", (chunk) => hash.update(chunk));
    stream.on("end", () => resolve(hash.digest("hex")));
    stream.on("error", reject);
  });
}

function hashesMatch(expected, actual) {
  return (
    typeof expected === "string" &&
    typeof actual === "string" &&
    expected.trim().toLowerCase() === actual.trim().toLowerCase() &&
    expected.trim().length > 0
  );
}

async function verifySha256File(filePath, sumsText, assetName) {
  const expected = parseSha256Sums(sumsText, assetName);
  if (!expected) {
    throw new Error(
      `checksum verification failed: SHA256SUMS.txt has no entry for ${assetName}.`
    );
  }
  const actual = await sha256File(filePath);
  if (!hashesMatch(expected, actual)) {
    throw new Error(
      `checksum mismatch for ${assetName}: expected SHA-256 ${expected} from SHA256SUMS.txt but the downloaded file hashes to ${actual}.`
    );
  }
  return actual;
}

function removeFileQuietly(filePath) {
  try {
    fs.rmSync(filePath, { force: true });
  } catch {
    /* ignore */
  }
}

function failChecksum(message, dest) {
  removeFileQuietly(dest);
  console.error(`rush-search install: ${message}`);
  console.error(
    "rush-search install: refusing to use the downloaded file; it has been deleted."
  );
  process.exitCode = 1;
}

function download(url, dest, redirectsLeft = 10) {
  return new Promise((resolve, reject) => {
    let parsed;
    try {
      parsed = new URL(url);
    } catch (err) {
      reject(err);
      return;
    }
    const transport =
      parsed.protocol === "http:" ? http : parsed.protocol === "https:" ? https : null;
    if (!transport) {
      reject(new Error(`unsupported protocol ${parsed.protocol} in ${url}`));
      return;
    }
    const req = transport.get(url, (res) => {
      if (res.statusCode >= 300 && res.statusCode < 400 && res.headers.location) {
        res.resume();
        if (redirectsLeft <= 0) {
          reject(new Error("too many redirects"));
          return;
        }
        let nextUrl;
        try {
          nextUrl = new URL(res.headers.location, url).toString();
        } catch (err) {
          reject(err);
          return;
        }
        resolve(download(nextUrl, dest, redirectsLeft - 1));
        return;
      }
      if (res.statusCode !== 200) {
        res.resume();
        reject(new Error(`HTTP ${res.statusCode} from ${url}`));
        return;
      }
      const out = fs.createWriteStream(dest);
      res.pipe(out);
      out.on("finish", () => out.close(() => resolve()));
      out.on("error", reject);
      res.on("error", reject);
    });
    req.on("error", reject);
    req.setTimeout(120000, () => req.destroy(new Error("download timed out")));
  });
}

async function main() {
  const pkg = require(path.join(__dirname, "..", "package.json"));
  const version = pkg.version;
  if (!version) {
    warnAlternatives(
      "package.json does not declare a version, so the release download URL cannot be built."
    );
    return;
  }
  const key = `${process.platform}-${process.arch}`;
  const target = ASSETS[key];

  const vendorDir = path.join(__dirname, "..", "vendor", key);
  fs.mkdirSync(vendorDir, { recursive: true });

  if (!target) {
    warnAlternatives(
      `no prebuilt binary is published for ${key} yet.`
    );
    return;
  }

  const dest = path.join(vendorDir, target.file);

  // Local mode: RUSH_SEARCH_BINARY points at an existing binary to copy
  // instead of downloading (used for offline/local testing). The file is
  // the user's own, so checksum verification is skipped in local mode.
  const local = process.env.RUSH_SEARCH_BINARY;
  if (local) {
    try {
      const stat = fs.statSync(local);
      if (!stat.isFile() || stat.size <= 0) {
        throw new Error(`RUSH_SEARCH_BINARY=${local} is not a non-empty file`);
      }
      fs.copyFileSync(local, dest);
      if (process.platform !== "win32") {
        fs.chmodSync(dest, 0o755);
      }
      console.log(`rush-search install: copied local binary ${local} -> ${dest}`);
      console.log("rush-search install: SHA-256 checksum verification skipped in local mode.");
      return;
    } catch (err) {
      warnAlternatives(`could not copy the local binary (${err.message}).`);
      return;
    }
  }

  const { assetUrl, sumsUrl } = buildReleaseUrls(version, target.asset);

  // Download unavailable (network error, HTTP error, timeout): keep the
  // legacy behaviour - warn with alternatives and let the npm install
  // itself succeed. This is deliberately different from a checksum
  // failure below, which always deletes the file and exits 1.
  // Re-running the installer always re-downloads and re-verifies.
  try {
    await download(assetUrl, dest, 10);
  } catch (err) {
    removeFileQuietly(dest);
    warnAlternatives(`failed to download ${target.asset} from ${assetUrl} (${err.message}).`);
    return;
  }

  let size = 0;
  try {
    size = fs.statSync(dest).size;
  } catch {
    size = 0;
  }
  if (size <= 0) {
    removeFileQuietly(dest);
    warnAlternatives(`downloaded file ${dest} is empty (size 0).`);
    return;
  }

  // Checksum verification: download SHA256SUMS.txt from the same release
  // base URL, compare the asset's SHA-256. Any failure here (sums file
  // cannot be downloaded, no entry for this asset, or hash mismatch) is
  // treated as unsafe: delete the downloaded file and exit 1.
  const sumsTemp = path.join(vendorDir, `.SHA256SUMS.txt.tmp-${process.pid}`);
  try {
    try {
      await download(sumsUrl, sumsTemp, 10);
    } catch (err) {
      failChecksum(
        `checksum verification failed: could not download SHA256SUMS.txt from ${sumsUrl} (${err.message}).`,
        dest
      );
      return;
    }
    let sumsText;
    try {
      sumsText = fs.readFileSync(sumsTemp, "utf8");
    } catch (err) {
      failChecksum(
        `checksum verification failed: could not read SHA256SUMS.txt (${err.message}).`,
        dest
      );
      return;
    }
    try {
      await verifySha256File(dest, sumsText, target.asset);
    } catch (err) {
      failChecksum(err.message, dest);
      return;
    }
  } finally {
    removeFileQuietly(sumsTemp);
  }

  if (process.platform !== "win32") {
    fs.chmodSync(dest, 0o755);
  }
  console.log(`rush-search install: downloaded ${target.asset} -> ${dest} (${size} bytes)`);
  console.log(`rush-search install: SHA-256 checksum verified for ${target.asset}.`);
}

module.exports = {
  ASSETS,
  REPO,
  RELEASES_URL,
  warnAlternatives,
  releaseBaseUrl,
  buildReleaseUrls,
  parseSha256Sums,
  sha256File,
  hashesMatch,
  verifySha256File,
  download,
  main,
};

if (require.main === module) {
  main().catch((err) => {
    warnAlternatives(`unexpected problem: ${err && err.message ? err.message : err}`);
  });
}
