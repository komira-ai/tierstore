//! Generates the messages, and the client and server stubs, of jobscheduler's `MountProvider`, which
//! tierstore serves, from `proto/jobscheduler/provider/v1/provider.proto`.
//!
//! The `.proto` is compiled by `protox`, a Rust implementation of `protoc`, so the build needs no
//! `protoc` binary and downloads nothing. The client stub is generated with the `client` feature
//! and the server stub with the `server` feature, so a consumer compiles only the half it uses.
//!
//! It also writes the compiled descriptors, comments included, as one encoded
//! `FileDescriptorSet` (`provider_descriptors.bin` in `OUT_DIR`), which the crate exports as
//! `provider::DESCRIPTORS` for a reader that derives what it serves from the proto.

#![expect(
    clippy::disallowed_macros,
    reason = "cargo reads the directives of a build script from its standard output"
)]

use std::error::Error;
use std::path::PathBuf;

use protox::prost::Message as _;

/// The directory cargo gives the script for what it writes.
#[expect(
    clippy::disallowed_methods,
    reason = "cargo names a build script's output directory only in OUT_DIR, which it sets itself"
)]
fn out_dir() -> Result<PathBuf, &'static str> {
    std::env::var_os("OUT_DIR")
        .map(PathBuf::from)
        .ok_or("cargo set no OUT_DIR")
}

fn main() -> Result<(), Box<dyn Error>> {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=proto");
    let protos = ["jobscheduler/provider/v1/provider.proto"];
    let descriptors = protox::compile(protos, ["proto"])?;
    std::fs::write(
        out_dir()?.join("provider_descriptors.bin"),
        descriptors.encode_to_vec(),
    )?;
    tonic_prost_build::configure()
        .build_client(cfg!(feature = "client"))
        .build_server(cfg!(feature = "server"))
        .compile_fds(descriptors)?;
    Ok(())
}
