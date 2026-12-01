// The Markdown of the hand-made pages, for programs: the page copy (content/<name>.html, the same file the page's
// <main> is made from) read as HTML and written as Markdown, so that /install.md says what /install/ says and cannot
// drift from it. A page of the guide needs none of this: its Markdown is its source (docs.ts rawMarkdown).
//
// The converter reads the subset of HTML the copy uses, and nothing else: headings, paragraphs, lists, tables, code
// blocks (with the copy's <span> colouring dropped), notices (as '>' quotes), the install tabs (each a '##' section),
// links, <code>, <strong>, <em>, and the home page's picture (its <title> and <desc> as a line of text; a picture that
// is only decoration, aria-hidden, is left out). Any other element, text outside a block, or a tag the copy does not
// close is an error, so a page that uses more is a build error and not a Markdown file that is quietly wrong.
//
// A link to a page that has Markdown is written to that Markdown ('/install/' as '/install.md', '/docs/keys/#rotation'
// as '/docs/keys.md#rotation'); every other link is kept as it is.

import { readFileSync } from 'fs';
import { join } from 'path';
import { decodeAttr } from './check-dist';
import { type Doc, docRoute, docsPages, EXAMPLE_CARDS, rawMarkdown, rawPath } from './docs';
import { escapeText } from './layout';
import { type Page, PAGES, rewriteLinks } from './pages';

interface El {
  tag: string;
  attrs: ReadonlyMap<string, string>;
  kids: HNode[];
}
type HNode = El | string;

/** A page of the site as it is served for programs: its route, the file of dist its Markdown is at, its title, one line about it, and the Markdown. */
export interface MdPage {
  route: string;
  path: string;
  title: string;
  summary: string;
  md: string;
}

/** The file a hand-made page's Markdown is served from: '/' is index.md, '/install/' is install.md. */
export function markdownPath(route: string): string {
  if (route === '/') return 'index.md';
  if (!/^\/[a-z0-9-]+\/$/.test(route)) throw new Error(`markdown: the route ${route} has no Markdown path (only '/' and '/<name>/' have)`);
  return `${route.slice(1, -1)}.md`;
}

/** Every page of the site with the file its Markdown is at: a hand-made page that is indexed (a moved page and the 404 are not), and every page of the guide. */
export function sitePages(docs: readonly Doc[]): Page[] {
  return [...PAGES.map((p) => (p.noindex === true ? p : { ...p, markdown: markdownPath(p.route) })), ...docsPages(docs)];
}

/** The examples as a list of links, in the place of the cards (docs.ts exampleCards) on a hand-made page. */
export function exampleList(docs: readonly Doc[]): string {
  const items = docs.filter((d) => d.stem.startsWith('examples/')).map((d) => `<li><a href="${docRoute(d.stem)}">${escapeText(d.title)}</a>: ${escapeText(d.summary)}</li>`);
  return `<ul>\n${items.join('\n')}\n</ul>`;
}

/** The copy as a tree. Every element must be closed by its own end tag (the copy writes no void element), and text holds no stray '<'. */
export function parseHtml(html: string, name: string): El {
  const fail = (why: string): never => {
    throw new Error(`markdown: ${name}: ${why}`);
  };
  const root: El = { tag: '#root', attrs: new Map(), kids: [] };
  const stack: El[] = [root];
  const text = (raw: string): void => {
    if (raw === '') return;
    if (/[<>]/.test(raw)) fail(`a '<' or '>' that is not part of a tag, in: ${raw.trim().slice(0, 60)}`);
    const decoded = decodeAttr(raw);
    if (decoded === null) fail(`an unknown character reference in: ${raw.trim().slice(0, 60)}`);
    stack[stack.length - 1].kids.push(decoded as string);
  };
  let at = 0;
  for (const m of html.matchAll(/<(\/?)([a-zA-Z][a-zA-Z0-9-]*)([^<>]*)>/g)) {
    const start = m.index as number;
    text(html.slice(at, start));
    at = start + m[0].length;
    const tag = m[2].toLowerCase();
    if (m[1] === '/') {
      const open = stack[stack.length - 1];
      if (stack.length === 1 || open.tag !== tag) fail(`</${tag}> where <${open.tag}> is open`);
      stack.pop();
      continue;
    }
    const attrs = new Map<string, string>();
    const rest = m[3].replace(/\s+([a-zA-Z][a-zA-Z0-9:-]*)(?:="([^"]*)")?/g, (_x, k: string, v: string | undefined) => {
      const value = decodeAttr(v ?? '');
      if (value === null) fail(`an unknown character reference in an attribute of <${tag}>`);
      attrs.set(k.toLowerCase(), value as string);
      return '';
    });
    if (rest.trim() !== '' && rest.trim() !== '/') fail(`<${tag}> has attributes that are not read: ${rest.trim()}`);
    if (rest.trim() === '/') fail(`<${tag} /> (every element of the copy has an end tag)`);
    const el: El = { tag, attrs, kids: [] };
    stack[stack.length - 1].kids.push(el);
    stack.push(el);
  }
  text(html.slice(at));
  if (stack.length !== 1) fail(`<${stack[stack.length - 1].tag}> is not closed`);
  return root;
}

/** Text as Markdown reads it literally: the characters that would start markup are escaped (a '_' inside a word, as in x86_64, starts none), and in a table cell the '|' that would end it. */
const escapeMd = (s: string, cell = false): string =>
  s.replace(cell ? /[\\`*[\]<|]/g : /[\\`*[\]<]/g, (c) => `\\${c}`).replace(/_/g, (c, at: number, all: string) => (/[A-Za-z0-9]/.test(all[at - 1] ?? '') && /[A-Za-z0-9]/.test(all[at + 1] ?? '') ? c : `\\${c}`));

/** A code span that holds `s`, with a fence of backticks longer than any run in it. */
function codeSpan(s: string): string {
  const runs = s.match(/`+/g) ?? [];
  const fence = '`'.repeat(Math.max(0, ...runs.map((r) => r.length)) + 1);
  const pad = s.startsWith('`') || s.endsWith('`') ? ' ' : '';
  return `${fence}${pad}${s}${pad}${fence}`;
}

/** A block's text with a leading character that would start other markup ('>', '#', '+', '-', '1.', '1)') escaped, so it stays a paragraph. */
const asParagraph = (s: string): string => s.replace(/^([>#+-])/, '\\$1').replace(/^(\d+)([.)])/, '$1\\$2');

const HEADINGS: Readonly<Record<string, number>> = { h1: 1, h2: 2, h3: 3, h4: 4 };
const classes = (el: El): string[] => (el.attrs.get('class') ?? '').split(/\s+/).filter((c) => c !== '');

/**
 * The Markdown of the copy `html`. `links` maps a route of the site to the file of dist its Markdown is at; `name`
 * names the copy in an error.
 */
export function htmlToMarkdown(html: string, name: string, links: ReadonlyMap<string, string>): string {
  const fail = (why: string): never => {
    throw new Error(`markdown: ${name}: ${why}`);
  };

  const target = (href: string): string => {
    const hash = href.indexOf('#');
    const path = hash < 0 ? href : href.slice(0, hash);
    const md = links.get(path);
    return md === undefined ? href : `/${md}${hash < 0 ? '' : href.slice(hash)}`;
  };

  /** The text of an element whose only markup may be <span> (a code block's colouring). */
  const textOf = (el: El): string =>
    el.kids
      .map((k) => {
        if (typeof k === 'string') return k;
        if (k.tag !== 'span') fail(`<${k.tag}> inside <${el.tag}> (only <span> is read there)`);
        return textOf(k);
      })
      .join('');

  const inline = (nodes: readonly HNode[]): string => nodes.map(inlineNode).join('').replace(/\s+/g, ' ').trim();

  /** Whether the running text being written is inside a table cell, where a '|' ends the cell. */
  let inCell = false;

  const inlineNode = (n: HNode): string => {
    if (typeof n === 'string') return escapeMd(n, inCell);
    switch (n.tag) {
      case 'a': {
        const href = n.attrs.get('href');
        if (href === undefined || href === '') return fail('an <a> without an href');
        return `[${inline(n.kids)}](${target(href as string)})`;
      }
      case 'code': {
        const code = textOf(n).replace(/\s+/g, ' ');
        // A code span cannot hold a '|' in a table cell: GitHub's tables end the cell there, and its escape would show.
        if (inCell && code.includes('|')) fail('a | inside <code> in a table cell');
        return codeSpan(code);
      }
      case 'strong':
        return `**${inline(n.kids)}**`;
      case 'em':
        return `*${inline(n.kids)}*`;
      case 'span':
        return n.attrs.get('aria-hidden') === 'true' ? '' : n.kids.map(inlineNode).join('');
      default:
        return fail(`<${n.tag}> in running text is not read`);
    }
  };

  const INLINE = new Set(['a', 'code', 'strong', 'em', 'span']);

  /** A list item: its text, or, when it holds blocks (a heading and a paragraph), the heading in bold and the rest after it. */
  const item = (li: El): string => {
    if (li.kids.every((k) => typeof k === 'string' || INLINE.has(k.tag))) return asParagraph(inline(li.kids));
    const parts: string[] = [];
    for (const k of li.kids) {
      if (typeof k === 'string') {
        if (k.trim() !== '') fail('text beside a block inside an <li>');
        continue;
      }
      if (HEADINGS[k.tag] !== undefined) parts.push(`**${inline(k.kids)}**:`);
      else if (k.tag === 'p') parts.push(inline(k.kids));
      else fail(`<${k.tag}> inside an <li> is not read`);
    }
    return parts.join(' ');
  };

  const cell = (el: El): string => {
    inCell = true;
    try {
      return inline(el.kids);
    } finally {
      inCell = false;
    }
  };

  const table = (el: El): string => {
    const rows: El[][] = [];
    const walk = (e: El): void => {
      for (const k of e.kids) {
        if (typeof k === 'string') {
          if (k.trim() !== '') fail('text inside a <table> outside a cell');
          continue;
        }
        if (k.tag === 'thead' || k.tag === 'tbody') walk(k);
        else if (k.tag === 'tr') rows.push(k.kids.flatMap((c): El[] => (typeof c !== 'string' ? [c] : c.trim() === '' ? [] : fail('text inside a <tr> outside a cell'))));
        else fail(`<${k.tag}> inside a <table> is not read`);
      }
    };
    walk(el);
    if (rows.length < 2) fail('a <table> needs a header row and a row');
    for (const r of rows) for (const c of r) if (c.tag !== 'th' && c.tag !== 'td') fail(`<${c.tag}> inside a <tr> is not read`);
    const width = rows[0].length;
    for (const r of rows) if (r.length !== width) fail(`a table row of ${r.length} cells under a header of ${width}`);
    const line = (r: El[]): string => `| ${r.map(cell).join(' | ')} |`;
    return [line(rows[0]), `|${rows[0].map(() => '---').join('|')}|`, ...rows.slice(1).map(line)].join('\n');
  };

  const pre = (el: El, lang: string): string => {
    const body = textOf(el).replace(/\n+$/, '');
    if (body.includes('```')) fail('a code block that holds ```');
    return `\`\`\`${lang}\n${body}\n\`\`\``;
  };

  const picture = (svg: El): string[] => {
    if (svg.attrs.get('aria-hidden') === 'true') return [];
    if (svg.attrs.get('role') !== 'img') return fail('an <svg> that is neither a picture (role="img") nor hidden (aria-hidden="true")');
    const part = (tag: string): string => {
      const el = svg.kids.find((k): k is El => typeof k !== 'string' && k.tag === tag);
      return el === undefined ? fail(`a picture without its <${tag}>`) : inline(el.kids);
    };
    return [`Picture: ${part('title')}. ${part('desc')}`];
  };

  const blocks = (nodes: readonly HNode[]): string[] => nodes.flatMap(block);

  const block = (n: HNode): string[] => {
    if (typeof n === 'string') return n.trim() === '' ? [] : fail(`text outside a paragraph: ${n.trim().slice(0, 60)}`);
    const level = HEADINGS[n.tag];
    if (level !== undefined) return [`${'#'.repeat(level)} ${inline(n.kids)}`];
    switch (n.tag) {
      case 'p':
      case 'figcaption': {
        const text = asParagraph(inline(n.kids));
        return text === '' ? [] : [text];
      }
      case 'ul':
      case 'ol': {
        const items = n.kids.filter((k) => typeof k !== 'string' || k.trim() !== '');
        if (items.length === 0) fail(`an empty <${n.tag}>`);
        return [
          items
            .map((k, i) => {
              if (typeof k === 'string' || k.tag !== 'li') return fail(`<${typeof k === 'string' ? 'text' : k.tag}> inside a <${n.tag}> is not read`);
              return `${n.tag === 'ol' ? `${i + 1}.` : '-'} ${item(k)}`;
            })
            .join('\n'),
        ];
      }
      case 'table':
        return [table(n)];
      case 'pre':
        return [pre(n, n.attrs.get('data-lang') ?? '')];
      case 'svg':
        return picture(n);
      case 'div':
        if (classes(n).includes('notice')) return [blocks(n.kids).map((b) => b.split('\n').map((l) => `> ${l}`).join('\n')).join('\n>\n')];
        return blocks(n.kids);
      case 'section': {
        const tab = n.attrs.get('data-tab');
        return tab === undefined ? blocks(n.kids) : [`## ${escapeMd(tab)}`, ...blocks(n.kids)];
      }
      case 'figure':
        return blocks(n.kids);
      default:
        return fail(`<${n.tag}> is not read`);
    }
  };

  const out = blocks(parseHtml(html, name).kids);
  if (out.length === 0 || !out[0].startsWith('# ')) fail('the copy does not start with an <h1>');
  return `${out.join('\n\n')}\n`;
}

/**
 * Every page of the site that is served as Markdown, in the order the site lists them: the hand-made pages (PAGES,
 * those that are indexed), then the guide (in the order of loadDocs). Each with its Markdown.
 */
export function markdownPages(contentDir: string, docs: readonly Doc[]): MdPage[] {
  const pages = sitePages(docs);
  const links = new Map<string, string>();
  for (const p of pages) if (p.markdown !== undefined) links.set(p.route, p.markdown);
  const hand = pages
    .filter((p) => p.html === undefined && p.markdown !== undefined)
    .map((p) => {
      const copy = readFileSync(join(contentDir, `${p.source}.html`), 'utf8').replace(EXAMPLE_CARDS, exampleList(docs));
      return { route: p.route, path: p.markdown as string, title: p.title, summary: p.description, md: htmlToMarkdown(rewriteLinks(copy, pages), `content/${p.source}.html`, links) };
    });
  const guide = docs.map((d) => ({ route: docRoute(d.stem), path: rawPath(d.stem), title: d.title, summary: d.summary, md: rawMarkdown(d) }));
  return [...hand, ...guide];
}
