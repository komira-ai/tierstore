//! `tierstore-docgen`: writes or checks the generated reference (the library's `main`).

fn main() -> std::process::ExitCode {
    tierstore_docgen::main(std::env::args_os().collect())
}
