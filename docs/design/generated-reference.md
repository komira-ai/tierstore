# The generated reference: API pages and architecture diagrams made from the repository

Status: **built, and superseded where it checks the pages in.** Main builds the generator
`crates/tierstore-docgen` and the site's reading of a `docs/reference/` directory (sections 1 to 4).
A generated page is a build output and is not checked in: `crates/tierstore/docs/reference/` is not
in the source tree, and `crates/tierstore-docgen/tests/current.rs` fails while it is. Where sections 1
and 4 say the pages are checked in, that the test compares them with the code, and that the site
lists them, that no longer holds. The path of a
request, the hand-over, the S3 front and the mount provider service are hand-written pages of the
guide (`crates/tierstore/docs/request-paths.md`, `handover.md`, `s3-front.md`, `mount-provider.md`),
whose files, functions and protocol declarations a test of the crate holds to the code
(`crates/tierstore/src/server/docs_claims_tests.rs`); the command line, the crate graph and the
public items of the interface crates have no page in the source tree. What section 5 leaves out is
not built.

This is the design of `crates/tierstore-docgen`, the program that writes the pages of
`crates/tierstore/docs/reference/`: the reference of the interfaces tierstore offers (its command line,
its S3 front, its mount provider service, the public items of its interface crates) and the
diagrams of its architecture (the graph of its crates, the path of a GET and of a PUT, the
hand-over of the sockets from one instance to the next). A person or a program that reads the site,
its raw Markdown or `llms-full.txt` learns from these pages what the code offers, and the pages can
say only what the code has.

## 1. Source and output

The output is the Markdown of `crates/tierstore/docs/reference/*.md`. It is checked in, so that it is
read where the rest of the guide is read (GitHub, the site's build, a checkout), and it is never
edited by hand: every page starts with a note that says so and names the command that writes it.

The sources are of two kinds:

- **The code**, read as data: the clap command tree of the `tierstore` binary and of its verbs
  (`tierstore::server::cli::commands`), the `.proto` file of the mount provider service (compiled with
  `protox`, its comments kept), the `Cargo.toml` and the crate-root documentation of every member,
  and the Rust source of the files the pages cite (parsed with `syn`).
- **The selection**, `crates/tierstore-docgen/src/spec.rs`: which S3 operation each handler of the
  front is, which functions make up the path of a GET, a PUT and the hand-over, and which crates'
  public items are listed. It says what to show; every fact on a page comes from the code.

`cargo run -p tierstore-docgen -- --root . --write` writes the pages (and removes a page it
wrote and no longer makes; a page a person put there is left, and the check names it); `--check` writes nothing and names each page that differs. The test
`crates/tierstore-docgen/tests/current.rs` makes them again from the same sources and fails, naming
each page, when one differs from the checked-in file or the directory holds another: a hand edit of
a page fails it, and so does a change of the code that the pages describe, until the pages are
written again in the same pull request. The test runs on the farm (`//crates/tierstore-docgen:test`,
whose BUCK file declares every file it reads) and in ci.yml.

## 2. What fails the build

- A command, subcommand or argument of the command line without help text (a hidden one too), a
  verb read by hand without a module doc comment, and a step of the update hook without a doc comment
  or that the binary does not read (`tierstore::server::update_hook::Step::ALL`).
- A service, call, message, field, enum or enum value of the `.proto` without a leading comment.
- An S3 handler, a step of every request, the dispatching function or the list of query parameters
  without a doc comment.
- A function the selection names that its file does not have (renamed, moved or removed), or has
  twice; a step of a path marked as a call that no earlier step's body calls; a handler or step of
  the S3 front that `Server::dispatch` does not call; a method `Server::dispatch` calls on `self` that
  the selection places neither as an operation nor as a step (a new operation the page would leave
  out).
- A public item, public field, variant or trait method of an interface crate without a doc comment,
  and a module of one whose file is missing.
- A member whose crate root has no doc comment, or whose manifest has no package name.
- Text the site's Markdown renderer would refuse or misread (an indented line or a table outside a
  fence, a heading deeper than `###`, a link or an unpaired `**` outside code spans, other than one
  `#` title), and words a Mermaid diagram reads as markup: the generator writes only the subset
  `site/tools/docs.ts` reads.

## 3. The knowledge graph

The facts come from an in-process graph the generator builds on every run from four sources:
`syn`'s syntax trees of the cited files (items, their doc comments, the calls in each function's
body, also inside macros such as `tokio::select!`), the members' `Cargo.toml` files (the crate graph),
`protox`'s descriptors with their source comments (the `.proto`), and clap's `Command` tree (the
command line).

Rejected:

- **rustdoc's JSON output** needs a nightly compiler, and the workspace's toolchain is a pinned stable
  one (`rust-toolchain.toml`).
- **SCIP or LSIF from rust-analyzer** is an external program and a large index; a farm action has no
  such program, and the pages need a few hundred facts, not every reference of the workspace.
- **`cargo metadata`** needs cargo at the time of the test; a farm action has no cargo. The manifests
  it would read are read directly, the workspace's dependency declarations included.

A call edge found by `syn` is a name: `self.backend.open_read(..)` is a call of something named
`open_read`. The generator does not resolve types, so a diagram's call arrow means "the caller's
body calls a function of this name", and the selection names which implementation the path takes
(`Proxy::open_read` behind `Arc<dyn Backend>`). An arrow that is not a call in the code (a message on
a socket, a step of the host updater) is drawn dashed and carries the selection's words for what
carries it; both of its ends are still checked to exist.

## 4. Where the pages go

The pages are in `crates/tierstore/docs/reference/`, a directory of their own beside the
hand-written guide, so that the source (the guide) and the output (the reference) never share a file.
The site's build (`crates/tierstore/site/tools/docs.ts`) reads them as pages under
`/docs/reference/<name>/`, serves each as Markdown at `/docs/reference/<name>.md`, lists them in
`llms.txt` under their own heading and includes them in `llms-full.txt`. Diagrams are Mermaid
fences: the site shows their text as a code block (its Content-Security-Policy runs no script of
another origin, so no Mermaid renderer), GitHub draws them, and a language model reads the text.

## 5. What it does not cover

- The S3 front has no schema; its operations are the handlers `Server::dispatch` calls, named by the
  selection with their S3 names. The request shape of each row is the selection's; the description is
  the handler's doc comment.
- There is no operator API: `docs/design/status.md` lists it (24.11) as unbuilt. When it lands with a
  `.proto`, the generator reads that file as it reads the mount provider's.
- The vendored subsets of the Remote Execution API in `crates/xtask/proto` are a client's copy of
  another project's interface, not tierstore's, and are not listed.
