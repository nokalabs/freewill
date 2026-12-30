#!/usr/bin/env node
'use strict';

const fs = require('node:fs');
const path = require('node:path');
const { spawnSync } = require('node:child_process');
const { ensureBinary, binaryPath } = require('../scripts/postinstall.js');

async function main() {
  let bin = binaryPath();
  if (!fs.existsSync(bin)) {
    try {
      bin = await ensureBinary();
    } catch (err) {
      console.error(`[freewill] Could not download prebuilt binary: ${err.message}`);
      console.error('Install via Cargo (`cargo install freewill`) or download the macOS .dmg from:');
      console.error('  https://github.com/nokalabs/freewill/releases');
      process.exit(1);
    }
  }

  const res = spawnSync(bin, process.argv.slice(2), { stdio: 'inherit' });
  if (res.error) {
    console.error(`[freewill] Failed to launch binary: ${res.error.message}`);
    process.exit(1);
  }
  process.exit(res.status ?? 0);
}

main();
