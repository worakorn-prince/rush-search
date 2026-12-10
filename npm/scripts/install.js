#!/usr/bin/env node
"use strict";

const fs = require("fs");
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

function download(url, dest, redirectsLeft) {
  return new Promise((resolve, reject) => {
    const req = https.get(url, (res) => {
      if (res.statusCode >= 300 && res.statusCode < 400 && res.headers.location) {
        res.resume();
        if (redirectsLeft <= 0) {
          reject(new Error("too many redirects"));
          return;
        }
        resolve(download(res.headers.location, dest, redirectsLeft - 1));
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
  // instead of downloading (used for offline/local testing).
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
      return;
    } catch (err) {
      warnAlternatives(`could not copy the local binary (${err.message}).`);
      return;
    }
  }

  const url = `https://github.com/${REPO}/releases/download/v${version}/${target.asset}`;
  try {
    await download(url, dest, 10);
  } catch (err) {
    try { fs.rmSync(dest, { force: true }); } catch { /* ignore */ }
    warnAlternatives(`failed to download ${target.asset} from ${url} (${err.message}).`);
    return;
  }

  let size = 0;
  try {
    size = fs.statSync(dest).size;
  } catch {
    size = 0;
  }
  if (size <= 0) {
    warnAlternatives(`downloaded file ${dest} is empty (size 0).`);
    return;
  }

  if (process.platform !== "win32") {
    fs.chmodSync(dest, 0o755);
  }
  console.log(`rush-search install: downloaded ${target.asset} -> ${dest} (${size} bytes)`);
}

main().catch((err) => {
  warnAlternatives(`unexpected problem: ${err && err.message ? err.message : err}`);
});
