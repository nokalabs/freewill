'use strict';

const fs = require('node:fs');
const path = require('node:path');
const os = require('node:os');
const https = require('node:https');
const { execFileSync } = require('node:child_process');

const pkg = require('../package.json');
const REPO = 'nokalabs/freewill';

function platformAssetName() {
  const plat = process.platform;
  const arch = process.arch;
  if (plat === 'darwin' && arch === 'arm64') return `freewill-v${pkg.version}-macos-arm64.tar.gz`;
  if (plat === 'darwin' && arch === 'x64') return `freewill-v${pkg.version}-macos-x64.tar.gz`;
  if (plat === 'linux' && arch === 'x64') return `freewill-v${pkg.version}-linux-x64.tar.gz`;
  throw new Error(`Unsupported platform/arch: ${plat}-${arch}`);
}

function vendorDir() {
  return path.join(__dirname, '..', 'vendor');
}

function binaryPath() {
  return path.join(vendorDir(), 'freewill');
}

function downloadFile(url, dest, redirects = 5) {
  return new Promise((resolve, reject) => {
    if (redirects <= 0) return reject(new Error('Too many redirects'));
    https.get(url, { headers: { 'User-Agent': `freewill-npm/${pkg.version}` } }, (res) => {
      if (res.statusCode >= 300 && res.statusCode < 400 && res.headers.location) {
        res.resume();
        return resolve(downloadFile(res.headers.location, dest, redirects - 1));
      }
      if (res.statusCode !== 200) {
        res.resume();
        return reject(new Error(`HTTP ${res.statusCode} fetching ${url}`));
      }
      const out = fs.createWriteStream(dest);
      res.pipe(out);
      out.on('finish', () => out.close(resolve));
      out.on('error', reject);
    }).on('error', reject);
  });
}

async function ensureBinary() {
  const bin = binaryPath();
  if (fs.existsSync(bin)) return bin;

  const asset = platformAssetName();
  const url = `https://github.com/${REPO}/releases/download/v${pkg.version}/${asset}`;
  const dir = vendorDir();
  fs.mkdirSync(dir, { recursive: true });
  const tmpArchive = path.join(os.tmpdir(), `${asset}.${process.pid}`);

  try {
    await downloadFile(url, tmpArchive);
    execFileSync('tar', ['-xzf', tmpArchive, '-C', dir], { stdio: 'ignore' });
    if (!fs.existsSync(bin)) {
      throw new Error(`Archive ${asset} did not contain freewill binary`);
    }
    fs.chmodSync(bin, 0o755);
    const macHelper = path.join(dir, 'freewill-mac-ui');
    if (fs.existsSync(macHelper)) fs.chmodSync(macHelper, 0o755);
    return bin;
  } finally {
    try { fs.unlinkSync(tmpArchive); } catch (_) {}
  }
}

module.exports = { ensureBinary, binaryPath };

if (require.main === module) {
  if (process.env.FREEWILL_SKIP_DOWNLOAD === '1') {
    process.exit(0);
  }
  ensureBinary().catch((err) => {
    console.warn(`[freewill] Skipping prebuilt binary download (${err.message}).`);
    console.warn('[freewill] Run `cargo install freewill` or download the macOS .dmg from GitHub Releases.');
  });
}
