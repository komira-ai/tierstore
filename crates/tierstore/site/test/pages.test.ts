// The home page and the Install page read as a newcomer's pages: a hero with a headline, a pitch, two buttons (Install, Read the docs)
// and the picture; an Examples band with three cards; plain words; one command block per install method, the long
// verification under Verify.
//
// Catches: an install block or a row of pills back in the hero; the old buttons; jargon of the code (entry format, marker format,
// reconciler, lease, water marks) in the home copy; a claim that the hot tier is an LRU; an Install page with more than one command
// block in a tab, or a method still labelled as not yet available; a tarball command that is for one platform only; prose
// wider than 640px; a home page or docs landing page that says tierstore is for build machines, or a pitch that drops the
// local cache, the two tiers, S3 or the mounted filesystem.

import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { join } from 'node:path';
import { test } from 'node:test';
import { assetDir, buildReal } from './support';

const dist = buildReal('pages');
const home = readFileSync(join(dist, 'index.html'), 'utf8');
const install = readFileSync(join(dist, 'install', 'index.html'), 'utf8');
const text = (html: string): string => html.replace(/<[^>]+>/g, '').replace(/&lt;/g, '<').replace(/&gt;/g, '>').replace(/&quot;/g, '"').replace(/&amp;/g, '&');
const hero = /<section class="hero">[\s\S]*?<\/section>/.exec(home)?.[0] ?? '';

test('the hero holds a headline, one paragraph, two buttons (Install, Read the docs) and the picture, and no install block or pills', () => {
  assert.equal(hero.match(/<h1\b/g)?.length, 1);
  assert.equal(hero.match(/<p class="lede/g)?.length, 1);
  assert.deepEqual([...hero.matchAll(/<a class="(button[^"]*)" href="([^"]*)">([^<]+)<\/a>/g)].map((m) => [m[1], m[2], m[3]]), [['button button-primary', '/install/', 'Install'], ['button', '/docs/', 'Read the docs']]);
  assert.ok(hero.includes('class="flow-svg"'));
  assert.doesNotMatch(hero, /install-block|class="pill"|class="tag|<commit>|&lt;commit&gt;|class="cmd/);
});

test('the home page is in plain words: none of the code\'s own terms for how a write or a drain is kept, and the hot tier is not called an LRU', () => {
  const words = text(home);
  for (const jargon of ['entry format', 'marker format', 'reconciler', 'lease', 'water-mark', 'water mark', 'promote', 'miss\\b', 'tombstone']) {
    assert.ok(!new RegExp(`\\b${jargon}`, 'i').test(words), `the home page says "${jargon}"`);
  }
  // (The Examples band has a cache that is an LRU, as the cards say; the claim is about the rest of the page.)
  const rest = text(home.replace(/<section class="band" id="examples">[\s\S]*?<\/section>/, ''));
  assert.doesNotMatch(rest, /\bLRU\b|least recently/i, 'the hot tier evicts the oldest written, it is not an LRU');
  assert.match(words, /a cache node, file only/);
  assert.match(words, /written longest ago/);
});

test('the home page says what tierstore is without making builds the point: object storage behind a local cache and a hot and a cold tier, reached over S3 or mounted as a filesystem', () => {
  const lede = text(/<p class="lede[^>]*>([\s\S]*?)<\/p>/.exec(hero)?.[1] ?? '');
  assert.match(lede, /local cache/);
  assert.match(lede, /hot and a cold tier/);
  assert.match(lede, /S3 bucket/);
  assert.match(lede, /mount[\s\S]*filesystem/);
  // Builds may be one example among others; the home page and the docs landing page never say tierstore is for build machines.
  assert.doesNotMatch(text(home), /build (machine|node)s?\b/i);
  assert.doesNotMatch(text(readFileSync(join(dist, 'docs', 'index.html'), 'utf8')), /build machines?\b/i);
});

test('the Examples band of the home page has three cards, each a link to its example with its picture', () => {
  const band = /<section class="band" id="examples">[\s\S]*?<\/section>/.exec(home)?.[0] ?? '';
  const cards = [...band.matchAll(/<li class="card"><a href="([^"]+)">([\s\S]*?)<\/a><\/li>/g)];
  assert.deepEqual(cards.map((c) => c[1]), ['/docs/examples/directory-as-bucket/', '/docs/examples/cache-in-front-of-s3/', '/docs/examples/cache-hot-cold/']);
  for (const c of cards) assert.ok(c[2].includes('<svg class="diagram-svg"') && /<h3>[^<]+<\/h3>/.test(c[2]), c[1]);
  assert.ok(!home.includes('{{example-cards}}'), 'the placeholder reached the page');
});

test('Install is short: five tabs with one command block each, Next, then Verify; no client snippets, no configuration', () => {
  assert.deepEqual([...install.matchAll(/<h2 id="([a-z-]+)"/g)].map((m) => m[1]), ['verify']);
  const panels = [...install.matchAll(/<div class="tab-panel"[^>]*>([\s\S]*?)\n<\/div>\n(?=<div class="tab-panel"|<\/div>)/g)];
  assert.equal(panels.length, 5);
  for (const p of panels) assert.equal(p[1].match(/<div class="code">/g)?.length, 1, 'one command block in a tab');
  assert.doesNotMatch(install, /\[\[interface\]\]|aws-sdk|boto3|forcePathStyle/);
});

test('Script is the first tab and Tarball the last; no tab or sentence says a method is for a later release', () => {
  const labels = [...install.matchAll(/role="tab"[^>]*>([^<]+)<\/button>/g)].map((m) => m[1]);
  assert.deepEqual(labels, ['Script', 'Homebrew', 'apt', 'dnf', 'Tarball']);
  const t = text(install);
  assert.doesNotMatch(t, /next release|Not in a release yet|until a release|from the next/i);
  const at = (needle: string): number => { const i = t.indexOf(needle); assert.ok(i > 0, needle); return i; };
  assert.ok(at('curl -fsSL https://tierstore.dev/install.sh | sh') < at('brew install komira-ai/tap/tierstore') && at('brew install komira-ai/tap/tierstore') < at('sudo apt install tierstore') && at('sudo apt install tierstore') < at('sudo dnf install tierstore') && at('sudo dnf install tierstore') < at('gh release download'));
  assert.match(t, /Signed-By: \/usr\/share\/keyrings\/komira-archive-keyring\.gpg/);
  assert.match(t, /https:\/\/packages\.komira\.ai\/apt\/komira-archive-keyring\.gpg/);
  assert.match(t, /sudo curl -fsSLo \/etc\/yum\.repos\.d\/komira\.repo https:\/\/packages\.komira\.ai\/rpm\/komira\.repo/);
});

test('the apt and dnf tabs check the version by the path the package installs to, and say it is not on the PATH', () => {
  const panels = [...install.matchAll(/<div class="tab-panel"[^>]*>([\s\S]*?)\n<\/div>\n(?=<div class="tab-panel"|<\/div>)/g)].map((m) => text(m[1]));
  for (const i of [2, 3]) {
    assert.match(panels[i], /\/usr\/libexec\/tierstore\/tierstore --version/, `tab ${i}`);
    assert.match(panels[i], /nothing on your PATH/, `tab ${i}`);
    assert.doesNotMatch(panels[i].replace('/usr/libexec/tierstore/tierstore --version', ''), /(^|\s)tierstore --version/, `tab ${i} runs the bare name`);
  }
  assert.match(panels[0], /~\/\.local\/bin\/tierstore --version/);
});

test('every install block is followed by a version check, and the page says which tabs Verify is for', () => {
  const panels = [...install.matchAll(/<div class="tab-panel"[^>]*>([\s\S]*?)\n<\/div>\n(?=<div class="tab-panel"|<\/div>)/g)].map((m) => text(m[1]));
  assert.equal(panels.length, 5);
  for (const p of panels) assert.match(p, /tierstore --version/);
  assert.match(text(install), /Verify the tarball[\s\S]*This is for the Tarball tab only\. The script checks its own download, and Homebrew, apt and dnf verify signatures themselves/);
  assert.deepEqual([...install.matchAll(/<h[34] id="([a-z-]+)"/g)].map((m) => m[1]).slice(0, 2), ['check-it', 'more-ways']);
});

test('the tarball block takes the platform of the machine it runs on: Linux or macOS, x86_64 or arm64, with its bundle and SHA256SUMS', () => {
  const all = text(install);
  const cmd = all.slice(all.indexOf('os=$(uname'), all.indexOf('./tierstore --version') + 30);
  assert.match(cmd, /uname -s \| sed 's\/Darwin\/macos\/; s\/Linux\/linux\/'/);
  assert.match(cmd, /uname -m \| sed 's\/aarch64\/arm64\/'/);
  assert.match(cmd, /--pattern "tierstore-\*-\$os-\$arch\.tar\.gz\*" --pattern SHA256SUMS/);
  assert.match(cmd, /\.\/tierstore --version/);
});

test('prose is 640px wide (40rem) and the page is 70rem', () => {
  const css = readFileSync(join(dist, assetDir(dist), 'site.css'), 'utf8');
  assert.match(css, /:root \{ --measure: 40rem; --wrap: 70rem; \}/);
  assert.match(css, /\.narrow > p, \.narrow > ul \{ max-width: var\(--measure\); \}/);
});
