//! The verb `tierstore mcp`: a Model Context Protocol server of the node's mount provider, for an
//! agent's MCP client. It serves nothing else and mounts nothing: each call of a tool is a call
//! of the provider on its Unix socket.
//!
//! ```text
//! tierstore mcp stdio --socket <provider socket> [--allow-writes]
//! ```
//!
//! `stdio` is MCP's stdio transport: the client starts the process and writes one JSON-RPC
//! message per line to its standard input; the server writes its answers, one per line, to its
//! standard output, and nothing else there; it ends, status 0, when its input ends. The tools are
//! made from `provider.proto` ([`tools`]): one for each method, its schemas from the request and
//! answer messages. Only the methods the proto marks as changing nothing (`Mount`) are offered,
//! unless `--allow-writes` is given; then `Prepare`, `Release` and `Sweep` are too. The protocol,
//! in both eras of the specification, is [`protocol`].
//!
//! `--socket` is the `socket` of the node's `[[interface]]` with `type = "mount-provider"`. The
//! server does not check it at start: a call of a tool that finds no provider there is a tool
//! error naming the socket, and the listing of the tools needs none.

mod call;
mod protocol;
#[cfg(test)]
pub(in crate::server) mod testing;
mod tools;

use std::ffi::OsString;
use std::io::Write;
use std::path::PathBuf;
use std::process::ExitCode;

use clap::{Parser, Subcommand};
use tierstore_trees_api::provider::DESCRIPTORS;
use tokio::io::{AsyncBufReadExt as _, AsyncRead, AsyncWrite, AsyncWriteExt as _, BufReader};

use self::call::CALL_BOUND;
use self::protocol::Server;
use self::tools::tools_of;
use super::{VerbError, block_on, finished, parsed};

/// The name of the verb.
pub(super) const VERB: &str = "mcp";

/// The arguments of the verb.
#[derive(Debug, Parser)]
#[command(about = "A Model Context Protocol server of the node's mount provider")]
pub(super) struct Args {
    /// The transport.
    #[command(subcommand)]
    transport: Transport,
}

/// The transports of the server.
#[derive(Debug, Subcommand)]
enum Transport {
    /// Serve MCP on standard input and output, one JSON-RPC message per line, until the input ends.
    Stdio(Stdio),
}

/// The flags of `stdio`.
#[derive(Debug, clap::Args)]
struct Stdio {
    /// The mount provider's Unix socket: the `socket` of the node's `[[interface]]` with
    /// `type = "mount-provider"`.
    #[arg(long)]
    socket: PathBuf,
    /// Offer the tools of the methods that change the provider's state (`Prepare`, `Release`,
    /// `Sweep`) too; without it only those that change nothing (`Mount`).
    #[arg(long)]
    allow_writes: bool,
}

/// The exit status of `tierstore mcp <args>`, serving the process's standard input and output.
pub(super) fn run(args: &[OsString], out: &mut dyn Write, err: &mut dyn Write) -> ExitCode {
    let args = match parsed::<Args>(VERB, args, out, err) {
        Ok(args) => args,
        Err(status) => return status,
    };
    let Transport::Stdio(stdio) = args.transport;
    let served = block_on(serve_stdio(
        &stdio,
        DESCRIPTORS,
        tokio::io::stdin(),
        tokio::io::stdout(),
    ));
    finished(VERB, served, err)
}

/// Serves the tools of `descriptors` as `stdio` says, reading `input` and writing `output`.
///
/// # Errors
/// The descriptors make no tools, or the input or the output failed.
async fn serve_stdio(
    stdio: &Stdio,
    descriptors: &[u8],
    input: impl AsyncRead + Unpin,
    output: impl AsyncWrite + Unpin,
) -> Result<(), VerbError> {
    let tools = tools_of(descriptors)
        .map_err(|why| VerbError::Refused(format!("the provider's descriptors: {why}")))?;
    let server = Server::new(tools, stdio.allow_writes, stdio.socket.clone(), CALL_BOUND);
    serve(server, input, output).await
}

/// Answers each line of `input` on `output`, in order, until `input` ends.
///
/// # Errors
/// A read of the input or a write of the output failed.
async fn serve(
    mut server: Server,
    input: impl AsyncRead + Unpin,
    mut output: impl AsyncWrite + Unpin,
) -> Result<(), VerbError> {
    let mut input = BufReader::new(input);
    let mut line = Vec::new();
    loop {
        line.clear();
        let read = input
            .read_until(b'\n', &mut line)
            .await
            .map_err(|why| VerbError::Refused(format!("reading the input: {why}")))?;
        if read == 0 {
            return Ok(());
        }
        if let Some(answer) = server.answer(&line).await {
            let mut text = answer.to_string();
            text.push('\n');
            output.write_all(text.as_bytes()).await?;
            output.flush().await?;
        }
    }
}

#[cfg(test)]
#[path = "mcp_tests.rs"]
mod tests;
