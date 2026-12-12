// The statements of the pages about what tierstore does not do, and the strings of the demo, held to the code.
//
// Catches: a page that says "not built" about something the code now does, and a demo line that is no longer what the
// program prints. The site says the per-node cache is a cache node (`[local_cache]` with `[cold_store]`),
// that the only counters `/metricz` has are the OCI front's and the cache's, and that the binary does not use `CachedStore`; the demo quotes the bodies of the
// probes. Each of those is read from the crate's source here, so when the code changes the test fails and says which
// page to update. The crate's source is the directory above the site's (crates/tierstore/src, and src/ once the
// crate is a repository of its own).

import assert from 'node:assert/strict';
import { readdirSync } from 'node:fs';
import { join, resolve } from 'node:path';
import { test } from 'node:test';
import { DOCS, read, SITE } from './support';

const SRC = resolve(SITE, '..', 'src');
const isTestFile = (f: string): boolean => /(_tests|_testing|testing)\.rs$/.test(f);

/** The binary's own source: main.rs, the tiers' counters (metrics.rs) and the server module's files that are not tests. */
function binarySource(): Map<string, string> {
  const files = new Map<string, string>([['main.rs', read(SRC, 'main.rs')], ['metrics.rs', read(SRC, 'metrics.rs')]]);
  const walk = (dir: string): void => {
    for (const e of readdirSync(join(SRC, dir), { withFileTypes: true }).sort((a, b) => a.name.localeCompare(b.name))) {
      if (e.isDirectory()) walk(`${dir}/${e.name}`);
      else if (e.name.endsWith('.rs') && !isTestFile(e.name)) files.set(`${dir}/${e.name}`, read(SRC, dir, e.name));
    }
  };
  walk('server');
  return files;
}

/**
 * What the compiler reads of a Rust file: the text without `#[cfg(test)]` items (the attribute, any attributes after it and
 * the item up to its closing brace or semicolon) and without comment lines, so that a literal in a test or a doc comment
 * proves nothing about the program.
 */
export function code(text: string): string {
  const lines = text.split('\n');
  const out: string[] = [];
  for (let i = 0; i < lines.length; i++) {
    if (/^\s*\/\//.test(lines[i])) continue;
    if (!/^\s*#\[cfg\(test\)\]\s*$/.test(lines[i])) {
      out.push(lines[i]);
      continue;
    }
    let depth = 0;
    let braced = false;
    for (i++; i < lines.length; i++) {
      if (!braced && /^\s*#\[/.test(lines[i])) continue;
      for (const c of lines[i]) {
        if (c === '{') { depth++; braced = true; } else if (c === '}') depth--;
      }
      if (braced ? depth <= 0 : /;\s*$/.test(lines[i])) break;
    }
  }
  return out.join('\n');
}

/** The files that export metrics, one a line, in the order of their paths. */
const EXPORTERS = new Set([
  'blocking.rs',
  'metrics.rs',
  'server/bounds.rs',
  'server/build_info.rs',
  'server/front_counts.rs',
  'server/handoff/sessions.rs',
  'server/heap.rs',
  'server/limits.rs',
  'server/local_cache/attaches.rs',
  'server/local_cache/commits.rs',
  'server/local_cache/descriptors.rs',
  'server/local_cache/extents/counts.rs',
  'server/local_cache/fs_bounds.rs',
  'server/local_cache/fs_holders.rs',
  'server/local_cache/index_bounds.rs',
  'server/local_cache/ingest_gauges.rs',
  'server/local_cache/large/entries_open.rs',
  'server/local_cache/large/stack.rs',
  'server/local_cache/large/wants_text.rs',
  'server/local_cache/list_refusals.rs',
  'server/local_cache/metrics.rs',
  'server/local_cache/opens.rs',
  'server/local_cache/outbox_metrics.rs',
  'server/local_cache/preparations.rs',
  'server/local_cache/prepare_times.rs',
  'server/local_cache/provider_unavailable.rs',
  'server/local_cache/requests.rs',
  'server/local_cache/runs.rs',
  'server/local_cache/starts.rs',
  'server/local_cache/tree_fill.rs',
  'server/local_cache/tree_lists.rs',
  'server/local_cache/trees/budget.rs',
  'server/local_cache/upstream_answers.rs',
  'server/local_cache/upstream_connections.rs',
  'server/local_cache/upstream_times.rs',
  'server/metricz.rs',
  'server/mod.rs',
  'server/oci/bounds.rs',
  'server/oci/metrics.rs',
  'server/process.rs',
  'server/read_buffers.rs',
  'server/treefs/kernel_queue.rs',
]);

/** What in the source no longer matches the pages. Each problem names the pages to change. */
export function staleClaims(src: ReadonlyMap<string, string>): string[] {
  const out: string[] = [];
  const all = [...src.entries()];
  const config = src.get('server/config.rs') ?? '';
  if (!/cache-node shape/.test(config) || !/\[local_cache\]/.test(config)) {
    out.push('config.rs no longer reads a cache node ([local_cache] with [cold_store]): update docs/configuration.md, docs/operations.md ("A cache node"), docs/index.md and content/index.html (the status table)');
  }
  for (const [name, text] of all) {
    if (!EXPORTERS.has(name) && /# TYPE |tierstore_cache_\{/.test(text)) out.push(`${name} exports metrics: the counters of the OCI front, the cache and the tiers (EXPORTERS) were the only ones; update docs/operations.md ("Metrics") and docs/metrics.md`);
    if (/\bCachedStore\b/.test(text)) out.push(`${name} uses CachedStore: the binary has a cache now; update docs/operations.md ("A cache node"), docs/examples/cache-in-front-of-s3.md and content/index.html`);
  }
  const routes = new Set([...(src.get('server/mod.rs') ?? '').matchAll(/\(true, "(\/[a-z]+)"/g)].map((m) => m[1]));
  const want = ['/healthz', '/metricz', '/readyz', '/usagez'];
  if ([...routes].sort().join() !== want.sort().join()) {
    out.push(`the probe routes in server/mod.rs are ${[...routes].sort().join(', ')}, not ${want.join(', ')}: update docs/operations.md ("Probes") and content/demo.html`);
  }
  const mod = code(src.get('server/mod.rs') ?? '');
  const metricz = code(src.get('server/metricz.rs') ?? '');
  const cli = code(src.get('server/cli.rs') ?? '');
  const info = code(src.get('server/build_info.rs') ?? '');
  // The start line, as the program formats it: `tierstore {VERSION} listen=...` (not a literal in a test).
  if (!/format!\("tierstore \{VERSION\} listen=/.test(cli)) {
    out.push('the start line "tierstore <version> listen=<address>" is no longer built by format!("tierstore {VERSION} listen=... in server/cli.rs: update content/demo.html');
  }
  // The metric names the pages give, as /metricz prints them: the type line and the sample, in code (not a doc comment).
  if (!/# TYPE tierstore_drain_late_requests_total counter\\n/.test(metricz) || !/tierstore_drain_late_requests_total \{/.test(metricz)) {
    out.push('server/metricz.rs no longer prints the type line and the sample of tierstore_drain_late_requests_total: update docs/metrics.md');
  }
  if (!/# TYPE tierstore_build_info gauge\\n/.test(info) || !/tierstore_build_info\{\{version=/.test(info)) {
    out.push('server/build_info.rs no longer prints the type line and the sample of tierstore_build_info: update docs/metrics.md');
  }
  // What content/demo.html ("Stop it: the drain") says the drain does: an answer says `Connection: close` when the
  // drain says so, and the drain (server/drain.rs) says so, once it is not ready.
  const drainSrc = code(src.get('server/drain.rs') ?? '');
  const closes = /pub\(super\) fn closes_answers\(&self\) -> bool \{\s*!self\.is_ready\(\)\s*\}/.test(drainSrc);
  if (!closes || !/if self\.drain\.closes_answers\(\) \{[^}]*from_static\("close"\)[^}]*insert\(CONNECTION/.test(mod)) {
    out.push('server/mod.rs no longer sets Connection: close on an answer while not ready: update content/demo.html ("Stop it: the drain")');
  }
  // The lingering close is server/linger.rs, used by server/mod.rs; its bound is the drain's (server/drain.rs), which
  // server/mod.rs makes from the header timeout, and the lingering close sleeps for that bound.
  const linger = code(src.get('server/linger.rs') ?? '');
  const drain = code(src.get('server/drain.rs') ?? '');
  // The lingering close begins when the drain says so, and it says so once it is not ready.
  const lingersInDrain = /pub\(super\) fn lingers\(&self\) -> bool \{\s*!self\.is_ready\(\)\s*\}/.test(drain)
    && /if this\.drain\.lingers\(\) \{/.test(linger);
  const lingers = /^mod linger;$/m.test(mod) && /\bLingering::new\(/.test(mod) && /^mod drain;$/m.test(mod) && lingersInDrain;
  const bounded = /Drain::new\(config\.header_timeout\b/.test(mod) && /fn linger_bound\(&self\) -> Duration \{\s*self\.linger_bound\s*\}/.test(drain)
    && /sleep\(drain\.linger_bound\(\)\)/.test(linger);
  if (!lingers || !bounded) {
    out.push('the lingering close (server/linger.rs, used by server/mod.rs, bounded by header_timeout through server/drain.rs) is gone: update content/demo.html ("Stop it: the drain")');
  }
  return out;
}

const page = (name: string): string => read(SITE, 'content', `${name}.html`);

test('the pages say what they say about the cache and metrics, so the code check below is not vacuous', () => {
  assert.match(read(DOCS, 'operations.md'), /the counters of the OCI read front/);
  assert.match(read(DOCS, 'configuration.md'), /A file for a cache node[\s\S]*?The file has `\[local_cache\]` and `\[cold_store\]` and no `\[hot_store\]`/);
  assert.match(page('index'), /a cache node, file only/);
  // The metric names the page gives exist in the source, and the demo says what the drain does.
  // (that they are printed by the program, not only named in a comment, is staleClaims' check.)
  for (const name of ['tierstore_build_info', 'tierstore_drain_late_requests_total']) assert.match(read(DOCS, 'metrics.md'), new RegExp(`\`${name}\``));
  assert.match(page('demo'), /<code>Connection: close<\/code>.*lingering close.*not answered 503/);
  assert.match(page('demo'), /reads until the client closes, for at most the header timeout, 60 seconds by default/);
});

test('the code still matches those statements', () => {
  assert.deepEqual(staleClaims(binarySource()), []);
});

test('the check can fail: a second metrics exporter, a CachedStore use and a dropped cache-node shape are each reported with the page to change', () => {
  const real = binarySource();
  const with_ = (name: string, f: (s: string) => string): Map<string, string> => new Map([...real].map(([k, v]) => [k, k === name ? f(v) : v]));
  // Planted in a file that is no exporter, so a file added to EXPORTERS later does not hide it.
  const planted = new Map([...real, ['server/planted.rs', '# TYPE x counter']]);
  assert.match(staleClaims(planted).join('\n'), /server\/planted\.rs exports metrics.*docs\/operations\.md/);
  assert.match(staleClaims(with_('main.rs', (s) => s + '\nuse tierstore::CachedStore;')).join('\n'), /uses CachedStore.*docs\/operations\.md/);
  assert.match(staleClaims(with_('server/config.rs', (s) => s.replace('cache-node shape', 'ok'))).join('\n'), /no longer reads a cache node.*docs\/configuration\.md/);
  assert.match(staleClaims(with_('server/mod.rs', (s) => s.replace('"/usagez"', '"/usagez2"'))).join('\n'), /probe routes/);
});

test('the check can fail: a literal in a test or a comment does not stand for what the program prints', () => {
  const real = binarySource();
  const with_ = (name: string, f: (s: string) => string): Map<string, string> => new Map([...real].map(([k, v]) => [k, k === name ? f(v) : v]));
  assert.deepEqual(staleClaims(real), []);
  // The start line: the real format! changes, and a test module still has a literal of the old shape.
  const startLine = with_('server/cli.rs', (s) => s.replace('format!("tierstore {VERSION} listen=', 'format!("tierstore {VERSION} listening=') + '\n#[cfg(test)]\nmod more {\n    const A: &str = "tierstore {version} listen={}";\n}\n');
  assert.match(staleClaims(startLine).join('\n'), /start line.*content\/demo\.html/);
  // The metrics: the exposition goes and the doc comment that names the metric stays.
  const noDrain = with_('server/metricz.rs', (s) => s.replace('# TYPE tierstore_drain_late_requests_total counter', '# TYPE tierstore_other counter').replace('tierstore_drain_late_requests_total {late}', 'tierstore_other {late}'));
  assert.ok(noDrain.get('server/metricz.rs')?.includes('`tierstore_drain_late_requests_total`'), 'the doc comment is still there');
  assert.match(staleClaims(noDrain).join('\n'), /tierstore_drain_late_requests_total.*docs\/metrics\.md/);
  const noInfo = with_('server/build_info.rs', (s) => s.replace('# TYPE tierstore_build_info gauge', '# TYPE tierstore_info gauge'));
  assert.match(staleClaims(noInfo).join('\n'), /tierstore_build_info.*docs\/metrics\.md/);
  // The drain: no Connection: close while not ready, and no lingering close.
  assert.match(staleClaims(with_('server/mod.rs', (s) => s.replace('response.headers_mut().insert(CONNECTION, close);', ''))).join('\n'), /Connection: close.*content\/demo\.html/);
  // ... nor when the drain no longer says so once it is not ready.
  assert.match(staleClaims(with_('server/drain.rs', (s) => s.replace(/(fn closes_answers\(&self\) -> bool \{\s*)!self\.is_ready\(\)/, '$1false'))).join('\n'), /Connection: close.*content\/demo\.html/);
  assert.match(staleClaims(with_('server/mod.rs', (s) => s.replace('Lingering::new(', 'Wrapped::new('))).join('\n'), /lingering close.*content\/demo\.html/);
  assert.match(staleClaims(new Map([...real].filter(([k]) => k !== 'server/linger.rs'))).join('\n'), /lingering close.*content\/demo\.html/);
  // Its bound: the drain made from something else than the header timeout, a linger that no longer sleeps for the
  // drain's bound, or a drain whose bound is no longer what it was made with; and a bound that is left only in a comment.
  assert.match(staleClaims(with_('server/mod.rs', (s) => s.replace('Drain::new(config.header_timeout', 'Drain::new(config.drain_deadline'))).join('\n'), /lingering close.*content\/demo\.html/);
  assert.match(staleClaims(with_('server/linger.rs', (s) => s.replace('sleep(drain.linger_bound())', 'sleep(Duration::MAX)'))).join('\n'), /lingering close.*content\/demo\.html/);
  assert.match(staleClaims(with_('server/linger.rs', (s) => s.replace('sleep(drain.linger_bound())', 'sleep(Duration::MAX)') + '\n// sleep(drain.linger_bound())\n')).join('\n'), /lingering close.*content\/demo\.html/);
  assert.match(staleClaims(with_('server/drain.rs', (s) => s.replace(/(fn linger_bound\(&self\) -> Duration \{\s*)self\.linger_bound/, '$1Duration::MAX'))).join('\n'), /lingering close.*content\/demo\.html/);
  // A shipped `lingers` that no longer reads the drain, or a lingering close that no longer asks it.
  assert.match(staleClaims(with_('server/drain.rs', (s) => s.replace(/(fn lingers\(&self\) -> bool \{\s*)!self\.is_ready\(\)/, '$1false'))).join('\n'), /lingering close.*content\/demo\.html/);
  assert.match(staleClaims(with_('server/linger.rs', (s) => s.replace('if this.drain.lingers() {', 'if false {'))).join('\n'), /lingering close.*content\/demo\.html/);
});

test('code() drops cfg(test) items and comment lines and keeps the rest', () => {
  const text = ['fn a() {}', '#[cfg(test)]', 'use x::y;', '#[cfg(test)]', '#[path = "t.rs"]', 'mod tests;', '/// doc', '#[cfg(test)]', 'mod t {', '    fn b() { }', '}', 'fn c() {}'].join('\n');
  assert.equal(code(text), 'fn a() {}\nfn c() {}');
});

test('every output line of the demo is a string the program prints', () => {
  const mod = binarySource().get('server/mod.rs') as string;
  for (const body of ['"ok"', '"ready"', '"draining"']) assert.ok(mod.includes(body), `${body} is not in server/mod.rs: update content/demo.html`);
  const probe = binarySource().get('server/usage_probe.rs') as string;
  assert.ok(probe.includes('no usage yet, {secs}s since start'), 'the /usagez body changed: update content/demo.html and docs/operations.md');
  assert.ok(probe.includes('usage published {secs}s ago'), 'the /usagez body changed: update content/demo.html and docs/operations.md');
  // (The start line is built by format!("tierstore {VERSION} listen=... in code; staleClaims checks that.)
  const demo = page('demo');
  for (const shown of ['tierstore &lt;version&gt; listen=127.0.0.1:9000', '<span class="o">ok</span>', '<span class="o">ready</span>', '<span class="o">draining</span>']) {
    assert.ok(demo.includes(shown), `the demo no longer shows ${shown}`);
  }
});
