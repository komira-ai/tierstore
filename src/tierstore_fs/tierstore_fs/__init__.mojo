# =============================================================================
# tierstore_fs: the FUSE adapter of the node's mount (docs/design/
# mojo-tierstore.md, step T13 of section 6), on komira's `fuse` and the tree
# core of src/tierstore_trees, and the put directory and the put ingest (step
# T14).
#
#   node_fs.mojo   the adapter: a request decoded, the core asked, the answer
#                  encoded on the descriptor that read it
#   answers.mojo   the core's answers as the kernel's structs and errnos
#   pages.mojo     the files whose pages the kernel keeps this process vouches
#                  for, and the notification that drops a file's attributes
#   session.mojo   INIT, the session's own opcodes and one reader's loop
#   serving.mojo   the mount's settings and options, its readers, its start
#                  and its stop
#   testing.mojo   the fake kernel and the sample tree of the tests
#   put_names.mojo    the names of the put directory
#   put_error.mojo    its refusals and their errnos
#   put_hasher.mojo   the hash of a staged file made while it is written
#   put_journal.mojo  the journal of the stage directory
#   put_replay.mojo   the names a journal leaves, and what a start found
#   put_stage.mojo    the staged files on their volume
#   put_store.mojo    the store: creates, writes, renames, commits, the sweep
#   put_upload.mojo   the upload of a commit through the cache
#   put_testing.mojo  the rig and the faulty stage of the put tests
#   ingest.mojo       the put ingest's names, ledger and scan
#   attachments_verb.mojo  the command `tierstore attachments --config <file>`:
#                     the node's control socket asked for its attachments
#   attachments_verb_testing.mojo  a control socket answering from a script,
#                     for the tests
#
# The NFS front of the node's mount on macOS (step T15):
#
#   nfs_fs.mojo        the file system it serves: komira's `nfs3_server`
#                      `NfsFileSystem` over the tree core
#   nfs_handle.mojo    its handles, and the epoch of the boot they carry
#   nfs_files.mojo     the files it keeps open between READs
#   nfs_front.mojo     its serving (a task per connection, a job per call)
#                      and its start and stop with the mount
#   nfs_mount.mojo     `mount_nfs`, the unmount, and the runner of commands
#   nfs_settings.mojo  the `fs.nfs` keys of the node file
#   nfs_testing.mojo   the Rust wire client and the fake runner of the tests
#
# The package root names the adapter, the mount and the NFS front (each in
# the README's examples); the pieces they are made of are imported from their
# modules.
# =============================================================================

from .attachments_verb import attachments_main, attachments_main_with
from .nfs_front import NfsFront, NfsLanes, NfsServing, start_nfs
from .nfs_fs import NodeNfs
from .nfs_handle import BootSource, epoch_of, handle_of
from .nfs_mount import Mounter, SystemRunner
from .nfs_settings import NfsSettings
from .node_fs import NodeFs
from .pages import Pages
from .serving import (
    ConnectionEnd,
    FsMount,
    FsSettings,
    MountEnd,
    Readers,
    init_config,
    lets_others_in,
    mount_options,
    serve_connection,
)
from .session import ReaderEnd, answer_init, max_read, read_buffer_len
