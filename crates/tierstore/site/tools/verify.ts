// Checks that a built dist/ is exactly what the build makes from the sources, so that no output is edited by hand:
// the sources (content/, static/, the guide in ../docs, the tools) are what is reviewed, and dist/ is never written
// but by build.ts. It builds the sources again into a scratch directory and compares the two trees file by file:
// a file whose bytes differ was changed after the build, a file the build does not make was added, and a file the
// build makes that is not there was removed. A clean dist/ passes because the build is deterministic: the same
// sources and the same pinned tsc give the same bytes (golden.test.ts holds two builds equal).
//
//   npm run verify    after `npm run build`: compares dist/ with a fresh build in build/verify-dist/

import { existsSync, readFileSync } from 'fs';
import { join, resolve } from 'path';
import { type BuildOptions, buildSite } from './build';
import { listFiles } from './check-dist';

/** What differs between `want` (a fresh build) and `have` (the tree to check), sorted; empty when they are the same. */
export function treeDiff(want: string, have: string): string[] {
  const a = listFiles(want);
  const b = new Set(listFiles(have));
  const problems: string[] = [];
  for (const f of a) {
    if (!b.has(f)) problems.push(`${f}: the build makes it and it is missing`);
    else if (!readFileSync(join(want, f)).equals(readFileSync(join(have, f)))) problems.push(`${f}: changed after the build (edited by hand?); run the build again`);
  }
  const made = new Set(a);
  for (const f of b) if (!made.has(f)) problems.push(`${f}: not made by the build (added by hand?)`);
  return problems.sort();
}

/** Builds the sources of `opts` into `scratch` and returns what differs from `opts.outDir`, which is not written. */
export function verifyBuilt(opts: BuildOptions, scratch: string): string[] {
  if (!existsSync(opts.outDir)) return [`${opts.outDir} does not exist: run npm run build first`];
  buildSite({ ...opts, outDir: scratch });
  return treeDiff(scratch, opts.outDir);
}

if (require.main === module) {
  // Compiled to site/build/tools/tools/verify.js.
  const site = resolve(__dirname, '..', '..', '..');
  const problems = verifyBuilt(
    {
      browserDir: join(site, 'build', 'browser'),
      staticDir: join(site, 'static'),
      contentDir: join(site, 'content'),
      docsDir: join(site, '..', 'docs'),
      outDir: join(site, 'dist'),
    },
    join(site, 'build', 'verify-dist'),
  );
  if (problems.length > 0) {
    process.stderr.write(`dist/ is not what the build makes from the sources:\n  ${problems.join('\n  ')}\n`);
    process.exit(1);
  }
  process.stdout.write('dist/ is what the build makes from the sources\n');
}
