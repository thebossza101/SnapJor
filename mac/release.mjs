// Builds, signs and packs a macOS release. Publishes nothing: it prints the commands for that.
// Usage: node mac/release.mjs
import { execFileSync } from 'node:child_process';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const MAC = path.dirname(fileURLToPath(import.meta.url));
const SECRETS = path.join(os.homedir(), '.tauri');
const UPDATE_KEY = path.join(SECRETS, 'snapjor-mac.key');
const KEYCHAIN = path.join(SECRETS, 'snapjor-mac.keychain-db');
const CERTIFICATE = 'SnapJor Self-Signed';
const CLI = '@tauri-apps/cli@2.13.1';

const run = (command, args, options = {}) => execFileSync(command, args, { stdio: 'inherit', ...options });
const read = (command, args, options = {}) => execFileSync(command, args, { encoding: 'utf8', ...options }).trim();

// A stable certificate lets macOS recognise the next version as the same app, so granted permissions can stay.
function createCertificate() {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'snapjor-cert-'));
  const file = (name) => path.join(dir, name);
  try {
    run('/usr/bin/openssl', ['req', '-x509', '-newkey', 'rsa:2048', '-nodes', '-days', '7300', '-subj', `/CN=${CERTIFICATE}`,
      '-addext', 'keyUsage=critical,digitalSignature', '-addext', 'extendedKeyUsage=critical,codeSigning',
      '-keyout', file('key.pem'), '-out', file('cert.pem')], { stdio: 'ignore' });
    run('/usr/bin/openssl', ['pkcs12', '-export', '-inkey', file('key.pem'), '-in', file('cert.pem'), '-out', file('cert.p12'), '-passout', 'pass:snapjor']);
    run('security', ['create-keychain', '-p', '', KEYCHAIN]);
    run('security', ['set-keychain-settings', KEYCHAIN]);
    run('security', ['import', file('cert.p12'), '-k', KEYCHAIN, '-P', 'snapjor', '-T', '/usr/bin/codesign']);
    run('security', ['set-key-partition-list', '-S', 'apple-tool:,apple:', '-s', '-k', '', KEYCHAIN], { stdio: 'ignore' });
    fs.chmodSync(KEYCHAIN, 0o600);
  } finally {
    fs.rmSync(dir, { recursive: true });
  }
}

function sign(app) {
  if (!fs.existsSync(KEYCHAIN)) createCertificate();
  run('security', ['unlock-keychain', '-p', '', KEYCHAIN]);
  const hash = read('security', ['find-identity', '-p', 'codesigning', KEYCHAIN]).match(/[0-9A-F]{40}/)[0];
  run('codesign', ['--force', '--sign', hash, '--keychain', KEYCHAIN, app]);
  run('codesign', ['--verify', '--strict', app]);
}

// Rollback needs every version that was ever published.
async function published(base) {
  const reply = await fetch(`${base}/download/mac-latest/mac-version.json`);
  if (reply.status === 404) return [];
  if (!reply.ok) throw new Error(`Reading the published versions failed: HTTP ${reply.status}`);
  return (await reply.json()).versions;
}

async function main() {
  const { version, releaseDate, changelog, repo } = JSON.parse(fs.readFileSync(path.join(MAC, 'version.json'), 'utf8'));
  const base = process.env.SNAPJOR_UPDATE_BASE || `https://github.com/${repo}/releases`;
  if (!fs.existsSync(UPDATE_KEY)) throw new Error(`${UPDATE_KEY} is missing. Installed apps accept only updates signed with it.`);
  const older = (await published(base)).filter((v) => v.version !== version);

  run('npx', ['--yes', CLI, 'build', '--bundles', 'app'], { cwd: MAC });
  const target = JSON.parse(read('cargo', ['metadata', '--no-deps', '--format-version', '1'], { cwd: path.join(MAC, 'src-tauri') })).target_directory;
  const bundle = path.join(target, 'release/bundle/macos');
  sign(path.join(bundle, 'SnapJor.app'));

  const out = path.join(MAC, 'dist', version);
  const name = `SnapJor_${version}_aarch64.app.tar.gz`;
  const archive = path.join(out, name);
  fs.mkdirSync(out, { recursive: true });
  run('tar', ['--no-mac-metadata', '-czf', archive, '-C', bundle, 'SnapJor.app']);
  run('npx', ['--yes', CLI, 'signer', 'sign', '-f', UPDATE_KEY, '-p', '', archive], { cwd: MAC, stdio: ['ignore', 'ignore', 'inherit'] });
  const manifest = {
    version,
    pub_date: new Date().toISOString(),
    platforms: { 'darwin-aarch64': { url: `${base}/download/v${version}/${name}`, signature: fs.readFileSync(`${archive}.sig`, 'utf8') } },
    releaseDate,
    changelog,
    versions: [{ version, releaseDate, changelog }, ...older]
  };
  const info = path.join(out, 'mac-version.json');
  fs.writeFileSync(info, JSON.stringify(manifest, null, 2));

  console.log(`\nReady: ${out}\nTo publish, run in this order:
  gh release view v${version} -R ${repo} >/dev/null 2>&1 || gh release create v${version} -R ${repo} --title "SnapJor v${version}" --notes ""
  gh release upload v${version} -R ${repo} "${archive}" "${info}"
  gh release view mac-latest -R ${repo} >/dev/null 2>&1 || gh release create mac-latest -R ${repo} --latest=false --title "SnapJor for macOS: newest version" --notes "Read by the in-app updater."
  gh release upload mac-latest -R ${repo} --clobber "${info}"`);
}

await main();
