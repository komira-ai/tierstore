// The files for programs that read the site: /llms.txt (the llmstxt.org format: a title, a summary, and links to the
// pages as Markdown), /llms-full.txt (every page in one file, in the order llms.txt lists them), and the Markdown of
// each page, at the page's address with .md (build.ts writes those from markdown.ts markdownPages).
//
// Both files list the same pages in the same order: the hand-made pages (Pages), the guide (Docs), the examples
// (Examples), then the pages generated from the code (Reference). check-dist.ts holds the built files to that: every
// Markdown file of dist is linked from llms.txt, every link of llms.txt to this site names a file of dist, and
// llms-full.txt has every linked page whole, in that order.

import type { MdPage } from './markdown';
import { DOMAIN, PACKAGING_URL, RELEASES_URL, REPO_URL, SITE_NAME, REPORT_URL } from './pages';

const BASE = `https://${DOMAIN}`;

const SUMMARY = 'tierstore is an open source S3 server in front of a small, fast store and a large, cheap one. Clients see one bucket and use any S3 client; new objects are written to the hot tier and copied to the cold tier in the background, and the hot tier removes the oldest objects the cold tier already holds when it fills. A tier is a directory or a self-hosted S3-compatible store (MinIO, RustFS) reached over http. It is configured by one TOML file.';

const isExample = (p: MdPage): boolean => p.route.startsWith('/docs/examples/');
/** A page of docs/reference/, generated from the code (docs.ts isGenerated). */
const isReference = (p: MdPage): boolean => p.route.startsWith('/docs/reference/');
const isGuide = (p: MdPage): boolean => p.route.startsWith('/docs/') && !isExample(p) && !isReference(p);

/** The pages in the order both files list them, in four sections: the hand-made pages, the guide, the examples, and the pages generated from the code. */
export function sections(pages: readonly MdPage[]): { title: string; pages: MdPage[] }[] {
  return [
    { title: 'Pages', pages: pages.filter((p) => !p.route.startsWith('/docs/')) },
    { title: 'Docs', pages: pages.filter(isGuide) },
    { title: 'Examples', pages: pages.filter(isExample) },
    { title: 'Reference', pages: pages.filter(isReference) },
  ];
}

/** The name llms.txt gives a page: its title, and 'Home' for the home page (whose title is its headline). */
const label = (p: MdPage): string => (p.route === '/' ? 'Home' : p.title);
const line = (p: MdPage): string => `- [${label(p)}](${BASE}/${p.path}): ${p.summary.replace(/\s+/g, ' ')}`;

export function llmsTxt(pages: readonly MdPage[]): string {
  return [
    `# ${SITE_NAME}`,
    '',
    `> ${SUMMARY}`,
    '',
    `The pages below are plain Markdown: every page of the site is served as Markdown at its address with .md (${BASE}/install/ as ${BASE}/install.md, ${BASE}/docs/keys/ as ${BASE}/docs/keys.md). ${BASE}/llms-full.txt has all of them in one file, in this order. Everything in the docs is checked against the source by a test of the repository; what is planned and not built is under a heading that says so.`,
    '',
    ...sections(pages).flatMap((s) => [`## ${s.title}`, '', ...s.pages.map(line), '']),
    '## Optional',
    '',
    `- [Technical report](${REPORT_URL}): why tierstore exists and how its tiers work`,
    `- [Source](${REPO_URL}): the repository`,
    `- [Releases](${RELEASES_URL}): the tarballs, their checksums and signatures`,
    `- [Packaging notes](${PACKAGING_URL}): the example unit and the stock SDK settings`,
    '',
  ].join('\n');
}

/** The line before each page of llms-full.txt: the page's address and its Markdown's. */
export const marker = (p: MdPage): string => `<!-- ${BASE}${p.route} (${BASE}/${p.path}) -->`;

export function llmsFull(pages: readonly MdPage[]): string {
  const parts = sections(pages)
    .flatMap((s) => s.pages)
    .map((p) => `${marker(p)}\n\n${p.md.trim()}\n`);
  return [`# ${SITE_NAME}: the site in one file`, '', `> ${SUMMARY}`, '', ...parts.flatMap((p) => [p, '---', ''])].join('\n').replace(/\n---\n$/, '\n');
}
