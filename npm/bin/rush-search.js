#!/usr/bin/env node
"use strict";

const fs = require("fs");
const path = require("path");
const { spawn } = require("child_process");

function vendorDir() {
  return path.join(
    __dirname,
    "..",
    "vendor",
    `${process.platform}-${process.arch}`
  );
}

function binaryName() {
  return process.platform === "win32" ? "rush-search.exe" : "rush-search";
}

function resolveBinary() {
  const candidates = [];
  if (process.env.RUSH_SEARCH_BINARY) {
    candidates.push(process.env.RUSH_SEARCH_BINARY);
  }
  candidates.push(path.join(vendorDir(), binaryName()));

  for (const candidate of candidates) {
    try {
      const stat = fs.statSync(candidate);
      if (stat.isFile() && stat.size > 0) {
        return candidate;
      }
    } catch {
      // fall through to the next candidate / error message below
    }
  }
  return null;
}

const binary = resolveBinary();

if (!binary) {
  console.error(
    [
      "rush-search: prebuilt binary not found.",
      "",
      "Fix one of these ways:",
      "  1. Reinstall so the postinstall step can download the binary:",
      "       npm install -g rush-search",
      "  2. Download it manually from GitHub Releases and put it on PATH",
      "     (or set RUSH_SEARCH_BINARY to its full path):",
      "       https://github.com/worakorn-prince/rush-search/releases",
      "  3. Build from source:",
      "       cargo install rush-search",
    ].join("\n")
  );
  process.exit(1);
}

const child = spawn(binary, process.argv.slice(2), { stdio: "inherit" });

child.on("error", (err) => {
  console.error(`rush-search: failed to start ${binary}: ${err.message}`);
  process.exit(1);
});

child.on("exit", (code, signal) => {
  if (signal) {
    process.kill(process.pid, signal);
    return;
  }
  process.exit(typeof code === "number" ? code : 1);
});
