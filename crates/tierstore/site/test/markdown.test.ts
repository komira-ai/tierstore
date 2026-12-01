// The files for programs that read the site: the Markdown of the hand-made pages (tools/markdown.ts), the link from
// each page to its Markdown, the checks check-dist.ts runs over llms.txt and llms-full.txt (llmsProblems), and the
// check that dist/ is what the build makes from the sources (tools/verify.ts).
//
// Catches: copy the converter does not read that would be written as wrong Markdown (an element it has no rule for,
// an unclosed tag, text outside a block, an unknown character reference); a hand-made page with no Markdown, or one
// whose Markdown says something other than its copy; a page that does not name its Markdown; a Markdown file that
// llms.txt does not list, a link of llms.txt that names nothing, a page left out of llms-full.txt or moved in it; an
// output file changed, added or removed after the build; and a generated file checked in among the sources.

import assert from 'node:assert/strict';
import { existsSync, readdirSync, unlinkSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';
import { test } from 'node:test';
import { checkDist, listFiles, llmsProblems } from '../tools/check-dist';
import { loadDocs } from '../tools/docs';
import { htmlToMarkdown, markdownPages, markdownPath } from '../tools/markdown';
import { PAGES } from '../tools/pages';
import { treeDiff, verifyBuilt } from '../tools/verify';
import { buildReal, copyTree, DOCS, plant, read, REPO, scratch, SITE, SITE_REL } from './support';

const dist = buildReal('markdown');
const docs = loadDocs(DOCS);
const pages = markdownPages(join(SITE, 'content'), docs);
const LINKS = new Map([
  ['/install/', 'install.md'],
  ['/docs/', 'docs/index.md'],
  ['/docs/keys/', 'docs/keys.md'],
]);
const md = (html: string): string => htmlToMarkdown(html, 'test.html', LINKS);
/** The problems llmsProblems finds in a tree. */
const llms = (tree: string): string[] => llmsProblems(tree, listFiles(tree));

// ---- the converter ----

test('headings, paragraphs and running text: code, bold, emphasis, and the characters that would start markup escaped', () => {
  assert.equal(
    md('<div class="narrow"><h1>A <em>cold</em> store</h1>\n<p class="lede">One   <strong>bucket</strong>,\n any <code>s3</code> client; a * b [c] x86_64 _f_ &lt;g&gt; &amp; h.</p>\n<h2 id="x">Two</h2><h3>Three</h3><h4>Four</h4></div>'),
    '# A *cold* store\n\nOne **bucket**, any `s3` client; a \\* b \\[c\\] x86_64 \\_f\\_ \\<g> & h.\n\n## Two\n\n### Three\n\n#### Four\n',
  );
  assert.equal(md('<h1>T</h1><p><code>a`b</code> and <code>`x</code></p>'), '# T\n\n``a`b`` and `` `x ``\n');
  assert.equal(md('<h1>T</h1><p>a<span aria-hidden="true"> hidden</span><span> shown</span></p><p>  </p>'), '# T\n\na shown\n');
  // Text that would open other markup at the start of a block stays a paragraph or a list item.
  assert.equal(
    md('<h1>T</h1><p>&gt; quoted</p><p># hash</p><p>- dash</p><p>+ plus</p><p>2026. a year</p><p>3) three</p><p>1x. not a number</p><ul><li>- item</li></ul>'),
    '# T\n\n\\> quoted\n\n\\# hash\n\n\\- dash\n\n\\+ plus\n\n2026\\. a year\n\n3\\) three\n\n1x. not a number\n\n- \\- item\n',
  );
});

test('a link to a page with Markdown is written to its Markdown, fragment kept; any other link is kept as it is', () => {
  assert.equal(
    md('<h1>T</h1><p><a href="/install/">Install</a>, <a href="/docs/keys/#rotation">keys</a>, <a href="/docs/">docs</a>, <a href="/why/">why</a>, <a href="/install.sh">script</a> and <a href="https://komira.ai/research/tierstore" rel="noopener">the report</a>.</p>'),
    '# T\n\n[Install](/install.md), [keys](/docs/keys.md#rotation), [docs](/docs/index.md), [why](/why/), [script](/install.sh) and [the report](https://komira.ai/research/tierstore).\n',
  );
});

test('a code block is a fence in its language, its colouring dropped and its text as written; a notice is a quote; tabs are sections', () => {
  const html = [
    '<h1>T</h1>',
    '<div class="tabs" data-tabs="x"><section data-tab="Script"><p>Run it.</p>',
    '<div class="code"><pre data-lang="sh"><span class="p">$</span> curl -fsSL https://tierstore.dev/install.sh | sh\n<span class="p">$</span> echo &lt;N&gt; &amp;&amp; true</pre></div></section>',
    '<section data-tab="Tarball"><div class="code transcript"><pre>a\n<span class="o">b</span>\n</pre></div></section></div>',
    '<div class="notice notice-warn"><p><strong>Note.</strong> One.</p><p>Two.</p></div>',
  ].join('\n');
  assert.equal(md(html), '# T\n\n## Script\n\nRun it.\n\n```sh\n$ curl -fsSL https://tierstore.dev/install.sh | sh\n$ echo <N> && true\n```\n\n## Tarball\n\n```\na\nb\n```\n\n> **Note.** One.\n>\n> Two.\n');
});

test('lists, a list item that holds a heading and a paragraph, and a table with a | in a cell', () => {
  const html = '<h1>T</h1><ul class="why-grid"><li><h3>Fast</h3><p>A write is confirmed.</p></li>\n<li>plain <a href="/install/">item</a></li></ul><ol><li>one</li><li>two</li></ol><div class="table-wrap"><table>\n<thead><tr><th>Thing</th><th>State</th></tr></thead>\n<tbody><tr><td>a | b</td><td><span class="tag tag-ok">works today</span></td></tr></tbody></table></div>';
  assert.equal(md(html), '# T\n\n- **Fast**: A write is confirmed.\n- plain [item](/install.md)\n\n1. one\n2. two\n\n| Thing | State |\n|---|---|\n| a \\| b | works today |\n');
});

test('a picture is a line of text from its title and description, and a picture that is decoration is left out', () => {
  const html = '<section class="hero"><svg aria-hidden="true" viewBox="0 0 1 1"><g><ellipse cx="1"></ellipse></g></svg><h1>T</h1><figure><svg role="img" aria-labelledby="t d"><title id="t">Requests</title><desc id="d">Clients send requests.</desc><g><text x="1">client</text></g></svg><figcaption>If the hot tier has it, it answers.</figcaption></figure></section>';
  assert.equal(md(html), '# T\n\nPicture: Requests. Clients send requests.\n\nIf the hot tier has it, it answers.\n');
});

test('copy the converter does not read is an error that names the file, not Markdown that is quietly wrong', () => {
  const bad = (html: string, why: RegExp): void => assert.throws(() => md(html), (e: Error) => /^markdown: test\.html: /.test(e.message) && why.test(e.message), html);
  bad('<h1>T</h1><blink>x</blink>', /<blink> is not read/);
  bad('<h1>T</h1><p>a <img src="x.png"></p>', /<img> is not closed|<\/p> where <img> is open/);
  bad('<h1>T</h1><p>a</div>', /<\/div> where <p> is open/);
  bad('<h1>T</h1><p>a', /<p> is not closed/);
  bad('<h1>T</h1></p>', /<\/p> where <#root> is open/);
  bad('<h1>T</h1><p>a<br /></p>', /every element of the copy has an end tag/);
  bad('<h1>T</h1><div>loose text</div>', /text outside a paragraph: loose text/);
  bad('<h1>T</h1><p>a &bogus; b</p>', /an unknown character reference/);
  bad('<h1>T</h1><p>a < b</p>', /a '<' or '>' that is not part of a tag/);
  bad('<h1>T</h1><p><a>x</a></p>', /an <a> without an href/);
  bad('<h1>T</h1><p>a <div>b</div></p>', /<div> in running text is not read/);
  bad('<h1>T</h1><pre>a <b>b</b></pre>', /<b> inside <pre> \(only <span> is read there\)/);
  bad('<h1>T</h1><pre>```</pre>', /a code block that holds ```/);
  bad('<h1>T</h1><svg viewBox="0 0 1 1"></svg>', /neither a picture/);
  bad('<h1>T</h1><svg role="img"><title>x</title></svg>', /a picture without its <desc>/);
  bad('<h1>T</h1><table><tr><th>a</th><th>b</th></tr><tr><td>c</td></tr></table>', /a table row of 1 cells under a header of 2/);
  bad('<h1>T</h1><table><tr><th>a</th></tr></table>', /a <table> needs a header row and a row/);
  bad('<h1>T</h1><table><caption>x</caption></table>', /<caption> inside a <table> is not read/);
  bad('<h1>T</h1><table><tr><th>a</th></tr><tr><td><code>a|b</code></td></tr></table>', /a \| inside <code> in a table cell/);
  bad('<h1>T</h1><ul></ul>', /an empty <ul>/);
  bad('<h1>T</h1><ul><p>x</p></ul>', /<p> inside a <ul> is not read/);
  bad('<h1>T</h1><ul><li><h3>a</h3><div>b</div></li></ul>', /<div> inside an <li> is not read/);
  bad('<h1>T</h1><p data-x=\'y\'>a</p>', /attributes that are not read/);
  bad('<p>no title</p>', /does not start with an <h1>/);
});

test('a hand-made page has its Markdown at its address with .md; a moved page and the 404 have none', () => {
  assert.equal(markdownPath('/'), 'index.md');
  assert.equal(markdownPath('/install/'), 'install.md');
  assert.throws(() => markdownPath('/docs/keys/'), /no Markdown path/);
  assert.throws(() => markdownPath('/404.html'), /no Markdown path/);
  const indexed = PAGES.filter((p) => p.noindex !== true).map((p) => p.route);
  assert.deepEqual(indexed, ['/', '/install/', '/demo/']);
  for (const route of indexed) {
    const page = pages.find((p) => p.route === route);
    assert.ok(page !== undefined, route);
    assert.equal(read(dist, page.path), page.md, `${page.path} is not the Markdown of ${route}`);
  }
  for (const gone of ['get-started.md', 'getting-started.md', 'why.md', '404.md']) assert.ok(!existsSync(join(dist, gone)), `${gone} is built`);
  assert.deepEqual(readdirSync(dist).filter((f) => f.endsWith('.md')).sort(), ['demo.md', 'index.md', 'install.md']);
});

test('the Markdown of a hand-made page says what its copy says: the headline, the commands, the examples and the links, as Markdown', () => {
  const home = read(dist, 'index.md');
  assert.match(home, /^# A hot tier in front of a \*cold store\*, behind one S3 endpoint\.\n\ntierstore is an S3 server in front of a small, fast store and a large, cheap one\./);
  assert.match(home, /^\[Install\]\(\/install\.md\) \[Read the docs\]\(\/docs\/index\.md\)$/m);
  assert.match(home, /^Picture: Requests through tierstore\. Clients send requests to one S3 endpoint\./m);
  assert.match(home, /^- \*\*New objects go to the fast tier\*\*: A write is confirmed as soon as the hot tier has the object\.$/m);
  for (const d of docs.filter((x) => x.stem.startsWith('examples/'))) assert.ok(home.includes(`- [${d.title}](/docs/${d.stem}.md): `), `the home page's Markdown lacks ${d.stem}`);
  assert.match(home, /^\| A container image \| none yet \|$/m);
  const install = read(dist, 'install.md');
  assert.deepEqual(install.match(/^## .+$/gm), ['## Script', '## Homebrew', '## apt', '## dnf', '## Tarball', '## Verify the tarball']);
  assert.ok(install.includes('```sh\n$ curl -fsSL https://tierstore.dev/install.sh | sh\n$ ~/.local/bin/tierstore --version\n```'));
  assert.ok(install.includes("sudo tee /etc/apt/sources.list.d/komira.sources >/dev/null <<'EOF'\n"), 'a code block keeps its text as written, entities decoded');
  const demo = read(dist, 'demo.md');
  assert.match(demo, /\[what tierstore requires of a store\]\(\/docs\/operations\.md#what-tierstore-requires-of-a-store\)/);
  assert.match(demo, /^> \*\*What is not shown\.\*\* /m);
  for (const page of [home, install, demo]) {
    const prose = page.replace(/```[\s\S]*?```/g, '').replace(/`[^`\n]*`/g, '');
    assert.doesNotMatch(prose, /<\/?[a-z]/, 'an HTML tag outside code in the Markdown');
    assert.doesNotMatch(prose, /&[a-z]+;|&#/, 'a character reference left in the Markdown');
  }
});

test('every indexed page names its Markdown in its head, and a moved page and the 404 name none', () => {
  const alt = (file: string): string[] => [...read(dist, file).matchAll(/<link rel="alternate" type="text\/markdown" href="([^"]+)">/g)].map((m) => m[1]);
  assert.deepEqual(alt('index.html'), ['/index.md']);
  assert.deepEqual(alt('install/index.html'), ['/install.md']);
  assert.deepEqual(alt('demo/index.html'), ['/demo.md']);
  assert.deepEqual(alt('docs/index.html'), ['/docs/index.md']);
  assert.deepEqual(alt('docs/keys/index.html'), ['/docs/keys.md']);
  assert.deepEqual(alt('docs/examples/cache-hot-cold/index.html'), ['/docs/examples/cache-hot-cold.md']);
  for (const f of ['404.html', 'get-started/index.html', 'getting-started/index.html', 'why/index.html']) assert.deepEqual(alt(f), [], f);
});

// ---- check-dist over the files for programs ----

test('the built site has no problem in its files for programs', () => {
  assert.deepEqual(llms(dist), []);
});

test('a Markdown file that llms.txt does not list is refused, whether llms.txt lost its line or the file was added', () => {
  const lost = copyTree(dist, 'md-lost-line');
  plant(lost, 'llms.txt', /^- \[Install\]\(https:\/\/tierstore\.dev\/install\.md\): .*\n/m, '');
  assert.deepEqual(llms(lost), ['install.md is not linked from llms.txt']);
  assert.throws(() => checkDist(lost), /install\.md is not linked from llms\.txt/);
  const added = copyTree(dist, 'md-added');
  writeFileSync(join(added, 'docs', 'extra.md'), '# Extra\n');
  assert.deepEqual(llms(added), ['docs/extra.md is not linked from llms.txt']);
});

test('a link of llms.txt that names no file of dist, that is not https, or a list line that is not a link, is refused', () => {
  const t = copyTree(dist, 'md-bad-links');
  plant(t, 'llms.txt', '## Optional\n\n', '## Optional\n\n- [Gone](https://tierstore.dev/docs/gone.md): x\n- [Frag](https://tierstore.dev/docs/keys.md#rotation): x\n- [Plain](http://example.org/): x\n- just text\n');
  assert.deepEqual(llms(t), [
    'llms.txt: https://tierstore.dev/docs/gone.md names no file of dist',
    'llms.txt: https://tierstore.dev/docs/keys.md#rotation names no file of dist',
    'llms.txt: http://example.org/ is not an https link',
    'llms.txt: a list line that is not a link: - just text',
  ]);
  const untitled = copyTree(dist, 'md-untitled');
  plant(untitled, 'llms.txt', /^# tierstore\n/, '');
  assert.deepEqual(llms(untitled), ['llms.txt: does not start with a "# " title and a "> " summary (llmstxt.org)']);
});

test('llms-full.txt that leaves a page out, lists it out of order, or holds other text for it is refused', () => {
  const left = copyTree(dist, 'md-full-left');
  plant(left, 'llms-full.txt', '(https://tierstore.dev/demo.md) -->', '(https://tierstore.dev/demo-gone.md) -->');
  assert.deepEqual(llms(left), ['llms-full.txt: demo.md is missing, or out of the order of llms.txt']);
  const swapped = copyTree(dist, 'md-full-order');
  const install = /^- \[Install\]\(https:\/\/tierstore\.dev\/install\.md\): .*\n/m;
  const line = (install.exec(read(swapped, 'llms.txt')) as RegExpExecArray)[0];
  plant(swapped, 'llms.txt', install, '');
  plant(swapped, 'llms.txt', /^(- \[Demo\]\(.*\n)/m, `$1${line}`);
  assert.deepEqual(llms(swapped), ['llms-full.txt: install.md is missing, or out of the order of llms.txt']);
  const appended = copyTree(dist, 'md-full-appended');
  plant(appended, 'llms-full.txt', '\n---\n\n<!-- https://tierstore.dev/install/ ', '\nA paragraph added by hand.\n\n---\n\n<!-- https://tierstore.dev/install/ ');
  assert.deepEqual(llms(appended), ['llms-full.txt: the text after the line naming index.md is not index.md']);
  const tail = copyTree(dist, 'md-full-tail');
  plant(tail, 'llms-full.txt', /\n$/, '\nA line added at the end.\n');
  // The last page of llms.txt is the one whose section ends the file.
  const last = [...read(tail, 'llms.txt').matchAll(/^- \[[^\]]+\]\(https:\/\/tierstore\.dev\/([^)]+\.md)\)/gm)].map((m) => m[1]).pop();
  assert.deepEqual(llms(tail), [`llms-full.txt: the text after the line naming ${last} is not ${last}`]);
  const edited = copyTree(dist, 'md-full-edited');
  plant(edited, 'llms-full.txt', '(https://tierstore.dev/docs/keys.md) -->\n\n# Keys and roles\n', '(https://tierstore.dev/docs/keys.md) -->\n\n# Keys and roles, edited\n');
  assert.deepEqual(llms(edited), ['llms-full.txt: the text after the line naming docs/keys.md is not docs/keys.md']);
});

test('a page that does not name its Markdown, or names one that is not in dist, is refused', () => {
  const none = copyTree(dist, 'md-no-alternate');
  plant(none, 'install/index.html', /<link rel="alternate" type="text\/markdown" href="\/install\.md">\n/, '');
  assert.throws(() => checkDist(none), /install\/index\.html: an indexed page names its Markdown once \(<link rel="alternate" type="text\/markdown">\); it names it 0 times/);
  const missing = copyTree(dist, 'md-alternate-missing');
  plant(missing, 'demo/index.html', 'href="/demo.md"', 'href="/demo-gone.md"');
  assert.throws(() => checkDist(missing), /demo\/index\.html: its Markdown \/demo-gone\.md is not a \.md file of dist/);
  const twice = copyTree(dist, 'md-alternate-twice');
  plant(twice, 'install/index.html', '<link rel="alternate" type="text/markdown" href="/install.md">', '<link rel="alternate" type="text/markdown" href="/install.md">\n<link rel="alternate" type="text/markdown" href="/install.md">');
  assert.throws(() => checkDist(twice), /install\/index\.html: an indexed page names its Markdown once .*; it names it 2 times/);
  for (const href of ['/install.html', '/install.md?x', 'install.md']) {
    const bad = copyTree(dist, 'md-alternate-shape');
    plant(bad, 'install/index.html', 'href="/install.md"', `href="${href}"`);
    assert.throws(() => checkDist(bad), new RegExp(`install/index\\.html: its Markdown ${href.replace(/[\\^$.*+?()[\]{}|]/g, '\\$&')} is not a \\.md file of dist`), href);
  }
  // A page that is not indexed needs no Markdown, and one that names a built one is let through.
  const stub = copyTree(dist, 'md-alternate-noindex');
  plant(stub, 'why/index.html', '</head>', '<link rel="alternate" type="text/markdown" href="/install.md">\n</head>');
  assert.doesNotThrow(() => checkDist(stub));
});

// ---- the outputs are what the build makes ----

test('a dist/ that is what the build makes passes; one changed, added to or cut after the build is refused, file by file', () => {
  const opts = { browserDir: join(SITE, 'build', 'browser'), staticDir: join(SITE, 'static'), contentDir: join(SITE, 'content'), docsDir: DOCS };
  const clean = copyTree(dist, 'verify-clean');
  assert.deepEqual(verifyBuilt({ ...opts, outDir: clean }, join(scratch('verify-fresh-a'), 'dist')), []);
  const edited = copyTree(dist, 'verify-edited');
  plant(edited, 'llms.txt', /\n$/, '\n- [Mine](https://tierstore.dev/install.md): added by hand\n');
  plant(edited, 'docs/keys.md', 'Keys', 'Keyz');
  writeFileSync(join(edited, 'notes.md'), '# Notes\n');
  unlinkSync(join(edited, 'demo.md'));
  assert.deepEqual(verifyBuilt({ ...opts, outDir: edited }, join(scratch('verify-fresh-b'), 'dist')), [
    'demo.md: the build makes it and it is missing',
    'docs/keys.md: changed after the build (edited by hand?); run the build again',
    'llms.txt: changed after the build (edited by hand?); run the build again',
    'notes.md: not made by the build (added by hand?)',
  ]);
  assert.deepEqual(treeDiff(dist, clean), []);
  const never = join(scratch('verify-never-built'), 'dist');
  assert.deepEqual(verifyBuilt({ ...opts, outDir: never }, join(scratch('verify-fresh-c'), 'dist')), [`${never} does not exist: run npm run build first`]);
});

test('no generated file is among the sources: dist/ and build/ are ignored, and no llms file or page Markdown is written by hand', () => {
  const ignored = read(SITE, '.gitignore').split('\n');
  assert.ok(ignored.includes('dist/') && ignored.includes('build/'), 'the site .gitignore keeps the outputs out of the repository');
  for (const dir of [join(SITE, 'content'), join(SITE, 'static'), DOCS]) {
    for (const f of listFiles(dir)) assert.ok(!/(^|\/)llms(-full)?\.txt$/.test(f), `${dir}/${f}: an llms file among the sources`);
  }
  for (const dir of [join(SITE, 'content'), join(SITE, 'static')]) for (const f of listFiles(dir)) assert.ok(!f.endsWith('.md'), `${dir}/${f}: Markdown among the page copy`);
});

test('both site workflows check dist/ against the sources after the build, and the publish workflow does it before handing dist/ on', () => {
  for (const file of ['tierstore-site.yml', 'tierstore-site-publish.yml']) {
    const wf = read(REPO, '.github', 'workflows', file);
    const build = wf.indexOf('      - run: npm run build\n');
    const verify = wf.indexOf('      - run: npm run verify\n');
    assert.ok(build > 0 && verify > build, `${file} runs npm run verify after npm run build`);
    if (file === 'tierstore-site-publish.yml') assert.ok(verify < wf.indexOf(`path: ${SITE_REL}/dist`), 'verify runs before the upload of dist/');
  }
  const pkg = JSON.parse(read(SITE, 'package.json')) as { scripts: Record<string, string> };
  assert.match(pkg.scripts.verify, /node build\/tools\/tools\/verify\.js$/);
});
