// Builds dist/: the prerendered pages and the hashed assets, then checks the result (check-dist.ts).
//
//   dist/index.html, 404.html, <route>/index.html   the pages (pages.ts), around the copy in content/ (layout.ts)
//   dist/<page>.md, docs/<name>.md, ...             each indexed page as Markdown, at its address with .md, for programs:
//                                                   a hand-made page's from its copy (markdown.ts), a docs page's
//                                                   (docs/<name>.md, docs/<dir>/<name>.md, <dir> is examples or
//                                                   reference) from the Markdown it is made from (docs.ts rawMarkdown)
//   dist/llms.txt, llms-full.txt                    those pages as a list of links and as one file (llms.ts)
//   dist/install.sh                                 the install script, static/install.sh byte for byte (INSTALL_SCRIPT)
//   dist/assets/<id>/                               the browser modules (build/browser, from tsc), the recorded data
//                                                   as modules (data/<name>.js, from content/data/<name>.json) and
//                                                   the stylesheets of static/
//
// <id> is the first 16 hex digits of a sha256 over the assets' sorted (path, bytes): the same inputs give the same id
// and the same bytes everywhere, with no clock or commit in them, so every stage deploys one artifact and an asset URL
// never serves two contents.

import { createHash } from 'crypto';
import { existsSync, mkdirSync, readFileSync, readdirSync, rmSync, writeFileSync } from 'fs';
import { dirname, join, resolve } from 'path';
import { checkDist, importsOf, INSTALL_SCRIPT, listFiles } from './check-dist';
import { renderPage, STYLESHEETS } from './layout';
import { EXAMPLE_CARDS, exampleCards, loadDocs } from './docs';
import { llmsFull, llmsTxt } from './llms';
import { markdownPages, sitePages } from './markdown';
import { highlightBlocks } from './highlight';
import { renderTabs } from './tabs';
import { outPath, rewriteLinks } from './pages';

export interface BuildOptions {
  /** tsc's browser output (build/browser): the modules the pages load and what they import. */
  browserDir: string;
  /** site/static: the stylesheets. */
  staticDir: string;
  /** site/content: the page copy (<name>.html) and the recorded data (data/<name>.json). */
  contentDir: string;
  /** crates/tierstore/docs: the operator guide, one page of the site for each .md file (docs.ts). */
  docsDir: string;
  /** Emptied and rewritten. */
  outDir: string;
  /** Run check-dist on the result (default). The tests turn it off to run each check on its own. */
  check?: boolean;
}

/** The asset id: sha256 over each (path, bytes) pair in path order, length-prefixed so no two sets collide. */
export function assetId(files: ReadonlyMap<string, Buffer>): string {
  const hash = createHash('sha256');
  for (const path of [...files.keys()].sort()) {
    const bytes = files.get(path) as Buffer;
    hash.update(`${Buffer.byteLength(path)}:${path}:${bytes.length}:`);
    hash.update(bytes);
  }
  return hash.digest('hex').slice(0, 16);
}

/** A recorded JSON file as an ES module: its text, verbatim, as the default export. */
export function dataModule(json: string): Buffer {
  JSON.parse(json);
  return Buffer.from(`export default ${json.trim()};\n`);
}

/** The modules reachable from the entries, entries included, sorted. */
export function moduleGraph(js: ReadonlyMap<string, Buffer>, entries: readonly string[]): string[] {
  const seen = new Set<string>(entries);
  const queue = [...entries];
  while (queue.length > 0) {
    const m = queue.shift() as string;
    const src = js.get(m);
    if (src === undefined) throw new Error(`build: ${m} is imported but was not compiled`);
    if (m.startsWith('data/')) continue;
    for (const dep of importsOf(m, src.toString('utf8'))) {
      if (!seen.has(dep)) {
        seen.add(dep);
        queue.push(dep);
      }
    }
  }
  return [...seen].sort();
}

function write(path: string, data: string | Buffer): void {
  mkdirSync(dirname(path), { recursive: true });
  writeFileSync(path, data);
}

export function buildSite(opts: BuildOptions): { id: string; files: string[] } {
  const compiled = new Map<string, Buffer>();
  for (const f of listFiles(opts.browserDir)) {
    if (f.endsWith('.js')) compiled.set(f, readFileSync(join(opts.browserDir, f)));
  }
  const dataDir = join(opts.contentDir, 'data');
  if (existsSync(dataDir)) {
    for (const f of readdirSync(dataDir).sort()) {
      if (f.endsWith('.json')) compiled.set(`data/${f.replace(/\.json$/, '.js')}`, dataModule(readFileSync(join(dataDir, f), 'utf8')));
    }
  }
  // Only the scripts the pages name and what they import ship (types.js-like modules of types only are never loaded).
  const docs = loadDocs(opts.docsDir);
  const pages = sitePages(docs);
  const entries = [...new Set(pages.flatMap((p) => p.scripts))].sort();
  for (const e of entries) if (!compiled.has(e)) throw new Error(`build: ${e} is missing; run tsc -p tsconfig.browser.json first`);
  const assets = new Map<string, Buffer>();
  for (const m of moduleGraph(compiled, entries)) assets.set(m, compiled.get(m) as Buffer);
  for (const css of STYLESHEETS) assets.set(css, readFileSync(join(opts.staticDir, css)));

  const id = assetId(assets);
  const refs = { base: `/assets/${id}/` };

  rmSync(opts.outDir, { recursive: true, force: true });
  for (const [path, bytes] of assets) write(join(opts.outDir, 'assets', id, path), bytes);
  for (const page of pages) {
    const copy = (page.html ?? readFileSync(join(opts.contentDir, `${page.source}.html`), 'utf8')).replace(EXAMPLE_CARDS, exampleCards(docs));
    const main = highlightBlocks(rewriteLinks(renderTabs(copy), pages));
    write(join(opts.outDir, outPath(page.route)), renderPage(page, main, refs));
  }

  // Every indexed page as Markdown, and the two files that list them for programs.
  const md = markdownPages(opts.contentDir, docs);
  for (const p of md) write(join(opts.outDir, p.path), p.md);
  write(join(opts.outDir, 'llms.txt'), llmsTxt(md));
  write(join(opts.outDir, 'llms-full.txt'), llmsFull(md));
  write(join(opts.outDir, INSTALL_SCRIPT), readFileSync(join(opts.staticDir, INSTALL_SCRIPT)));

  if (opts.check !== false) checkDist(opts.outDir);
  return { id, files: listFiles(opts.outDir) };
}

if (require.main === module) {
  // Compiled to site/build/tools/tools/build.js.
  const site = resolve(__dirname, '..', '..', '..');
  const { id, files } = buildSite({
    browserDir: join(site, 'build', 'browser'),
    staticDir: join(site, 'static'),
    contentDir: join(site, 'content'),
    docsDir: join(site, '..', 'docs'),
    outDir: join(site, 'dist'),
  });
  process.stdout.write(`dist: ${files.length} files, assets/${id}/\n`);
}
