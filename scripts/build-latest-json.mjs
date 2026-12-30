// build-latest-json.mjs — assemble the Tauri updater endpoint from a release.
// usage: node scripts/build-latest-json.mjs <tag> <sigsDir> <outFile>
//
// Reads the updater signature files produced by each platform build job
// (uploaded as CI artifacts), matches them against the release assets that
// tauri-action already uploaded, and emits the latest.json the updater plugin
// fetches. Run only from CI (needs GITHUB_REPOSITORY + network).

import { readFileSync, readdirSync, writeFileSync } from "node:fs";
import path from "node:path";

const [tag, sigsDir, out] = process.argv.slice(2);
if (!tag || !sigsDir || !out) {
  console.error("usage: build-latest-json.mjs <tag> <sigsDir> <out>");
  process.exit(1);
}
const version = tag.replace(/^v/, "");
const repo = process.env.GITHUB_REPOSITORY || "klaynation/kuraplay";

// Draft releases are invisible to anonymous API calls (404). Authenticate with
// the workflow token so the lookup sees the draft tauri-action just created.
const headers = { Accept: "application/vnd.github+json" };
if (process.env.GH_TOKEN) headers.Authorization = `Bearer ${process.env.GH_TOKEN}`;
// The by-tag endpoint 404s for DRAFT releases even with a token. List releases
// (authenticated) and match tag_name instead: this sees drafts AND published.
const api = await fetch(`https://api.github.com/repos/${repo}/releases?per_page=100`, { headers });
if (!api.ok) {
  console.error(`release list failed: HTTP ${api.status}`);
  process.exit(1);
}
const release = (await api.json()).find((r) => r.tag_name === tag);
if (!release) {
  console.error(`no release (draft or published) found for tag ${tag}`);
  process.exit(1);
}
const assets = release.assets || [];

const urlOf = (test) => assets.find((a) => test(a.name))?.browser_download_url || null;
const collectFiles = (dir) =>
  readdirSync(dir, { withFileTypes: true }).flatMap((entry) => {
    const fullPath = path.join(dir, entry.name);
    return entry.isDirectory() ? collectFiles(fullPath) : [fullPath];
  });

const signatureFiles = collectFiles(sigsDir);

console.log(
  "Downloaded signature files:",
  signatureFiles.map((file) => path.relative(sigsDir, file))
);

const sigOf = (test) => {
  const file = signatureFiles.find((file) => test(path.basename(file)));
  return file ? readFileSync(file, "utf8").trim() : "";
};

const platforms = {};

const winUrl = urlOf((n) => n.includes("x64") && n.endsWith("-setup.exe"));
const winSig = sigOf((n) => n.endsWith(".exe.sig"));
if (winUrl && winSig) platforms["windows-x86_64"] = { signature: winSig, url: winUrl };

// macOS updater installs from the .app.tar.gz bundle (not the .dmg, which is
// for manual downloads only). The universal build serves both architectures.
const macUrl = urlOf((n) => n.endsWith(".app.tar.gz"));
const macSig = sigOf((n) => n.endsWith(".app.tar.gz.sig"));
if (macUrl && macSig) {
  platforms["darwin-aarch64"] = { signature: macSig, url: macUrl };
  platforms["darwin-x86_64"] = { signature: macSig, url: macUrl };
}

const linUrl = urlOf((n) => n.endsWith(".AppImage"));
const linSig = sigOf((n) => n.endsWith(".AppImage.sig"));
if (linUrl && linSig) platforms["linux-x86_64"] = { signature: linSig, url: linUrl };

if (Object.keys(platforms).length === 0) {
  console.error("no platform entries assembled - check artifacts and release assets");
  process.exit(1);
}

writeFileSync(
  out,
  JSON.stringify(
    {
      version,
      notes: `https://github.com/${repo}/releases/tag/${tag}`,
      pub_date: new Date().toISOString(),
      platforms,
    },
    null,
    2
  ) + "\n"
);
console.log("latest.json platforms:", Object.keys(platforms).join(", "));
