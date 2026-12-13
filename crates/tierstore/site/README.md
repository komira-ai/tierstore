# site: what tierstore.dev serves besides its pages

The pages of tierstore.dev are the operator guide, `../docs/*.md`, written by hand. `../docs.toml` names them and
`//crates/tierstore:docs` (buildrules' docs tools, `docs_site`) builds the site from them; `../docs/index.md` is the home
page. A script a page runs in a browser comes from buildrules too (its `tools/docs/browser`, shipped as
release assets of its docs tools), never from here. The build writes the site to `buck-out`; no workflow publishes it.

What is left here is the one file of the site that the docs tools do not make:

| Path | What |
|---|---|
| `static/install.sh` | the install script, served at `https://tierstore.dev/install.sh`: POSIX `sh`, flags only (`--version`, `--prefix`, `--system`, `--base-url`). It reads `releases/latest.json` (or takes the version), downloads the platform's tarball and `SHA256SUMS` from `releases/<V>/`, refuses unless the SHA-256 matches, and places the binary; it starts nothing. Its behaviour is held by `crates/xtask/tests/install_script.rs`, which runs it with `sh` against a fake release tree and a fake `curl`. `docsite check-dist` lets no `.sh` file into a site, so whatever publishes the site has to put it at the root beside the built pages |

No TypeScript file belongs here: `no_typescript_site_files_remain` (`../src/server/docs_site_files_tests.rs`) fails on
one at any depth.
