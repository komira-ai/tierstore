# The farm Mac's slow input fetch, re-measured, and the JUKEBOX wait behind it

The Mac arm of komira-ai/tierstore#474 was measured again on 2026-11-30, 04:43-05:07Z, with the targets of `measure/zig-toolchain`
(README there). Eight salted trees were written on a farm Mac, and each was read back five times, one job at a time. A ninth tree
was written first, to check the method, and is in no table. The release on the
Macs is taken to be 0.3.221. That is inferred, not read from the hosts: no Mac can be reached from the machine that ran the builds.

**Answer.**
- **The slow mode remains.** One fetch of 48 took 40.69 s. The other 47 took 5.61-11.56 s.
- **The fetch is the copy of the tree through the Mac's NFS mount.** The farm's task times the read of the Action and the copy of
  every file of the input root, one file at a time, out of the mount into the job's directory.
- **A wait in the NFS front makes it worse.** A read whose fill takes longer than `fs.nfs.jukebox_after` (5 s until this change) is
  answered `NFS3ERR_JUKEBOX`. macOS then sleeps 4 s, 8, 16 and 30 s at most before it asks again, so the read is answered only at
  about 9, 22 or 43 s after it was sent. This is from the code, not measured (below).
- **The default is now 20 s.** The change is in this pull request.

## The fetches

Seconds of `input_fetch_completed - input_fetch_start` in the ActionResult's execution metadata (REAPI `GetActionResult` of each
action's digest, read once after its build).

| | n | median | least-most |
|---|---|---|---|
| reads | 40 | 7.83 | 5.65-40.69 |
| writes (the input is the unsalted toolchain) | 8 | 5.83 | 5.61-11.56 |

The 47 fetches below 12 s fall into groups: 18 at 5.61-5.93 s, 6 at 7.08-7.23 s, 17 at 7.75-9.43 s, and 6 at 10.58-11.56 s. Five of
the last group are at 10.58-10.77 s, 4.95 s over the floor. That is inferred to be a timer, not bytes, since the same tree's bytes
take 5.6 s on the next read.

Only 1 of 48 was slow, against about half in komira-ai/tierstore#474. The farm was quiet: every build waited less than a minute in
the queue. komira-ai/tierstore#474's runs were made on a full farm. That the slow mode follows the load is inferred, not measured.

Not known here: which Mac ran each job. The ActionResult names no worker, and a Mac reader's report has no host. So reads are not
classed cold or warm.

## Where the slow fetch waits

From the code of the three parts, not measured.

- **The farm's task** times the read of the Action and Command and the copy of the input root
  (the functions `read` and `copy_tree` of its materializing step). The copy reads every file of the tree through the NFS mount, one at a time.
  The mount of the tree is made before the timer starts.
- **tierstore's NFS front** answers a READ from the open cache file of its blob. When the blob is not in the cache, it waits for the
  fill for `fs.nfs.jukebox_after`, then answers `NFS3ERR_JUKEBOX` while the fill goes on (`TreeNfs::file`, `nfs/fs.rs`).
- **macOS's NFS client** sleeps after a JUKEBOX before it sends the READ again: 4 s the first time, twice as long each time after,
  at most 30 s (`nfs_request_finish`, `kext/nfs_socket.c` of apple-oss-distributions/NFS; `NFS_TRYLATERDEL` is 4). With a wait of
  5 s, a READ is answered in the windows 0-5, 9-14, 22-27 and 43-48 s after it was sent. A fill that ends between them is answered at
  the start of the next. So a fill of 15 s is answered at about 22 s, and one of 28 s at about 43 s.
- **The same client** counts the mount as unresponsive when it sleeps 5 s or more after a JUKEBOX, that is from the second one on
  (`NFS_TPRINTF_INITIAL_DELAY` is 5). Being unresponsive starts the mount's dead timeout (`deadtimeout`, 120 s on a farm Mac). The
  mount turns back to responsive only when no request is waiting after a JUKEBOX. A read the server holds is not sent again over
  TCP. Once it has timed out three times and more than about 5 s have passed since it was sent or since the last answer without an
  error, the client reports the server not responding, until an answer comes (`nfs_request_timer`; `NFS_TPRINTF_DELAY` less
  `NFS_TPRINTF_INITIAL_DELAY`).

With a wait of 20 s, a fill of up to 20 s is answered when it ends, with no sleep. The mount still counts as unresponsive while a
read is held more than about 5 s, as it did from the second JUKEBOX, and turns back when the answer comes; the dead timeout bounds
both, and it is more than `fs.fetch_timeout`. So the change makes the answer earlier and the unresponsive spell shorter; it does not
remove that spell. The update hook's reads through the front are bounded at 30 s, and its check trees are in memory.

What this does not settle: why a fill on a Mac sometimes takes more than 14 s. The front has no count of JUKEBOX answers, and the
Macs' `/metricz` and `nfsstat -c` could not be read. komira-ai/tierstore#474 says what would settle it.

## Linux, after komira-ai/tierstore#574

The same day, 05:00-05:45Z, two salted trees were written and read on the Linux build nodes, 4 reads each. The reads of a third
tree were still waiting in the farm's queue after 6 minutes and were stopped; it is in no table. Seconds of
`passes[0].read_ns`, 16 threads.

| | n | median | least-most | before (komira-ai/tierstore#474) |
|---|---|---|---|---|
| first read of the tree on its node | 6 | 5.77 | 4.33-6.80 | writer's node 11.38 [10.24-14.34], cold 13.87 [10.77-19.48] |
| a later read on a node that read it | 2 | 2.05 | 1.54-2.55 | 8.84 [2.42-12.73] |

Nodes are told apart by the boot id in each report. The writer's node is not known: no record here names the node of a write. So the
first reads are one class, the writer's node among them or not. The 1-minute load average of the nodes was 36.09-134.40. The second pass of each read, in the same job, took 1.18-1.88 s.

## Commands

The README's commands, with `ts_zig.salt`, from the repository root:

```sh
buck2 build //measure/zig-toolchain:zig_tree_macos -c ts_zig.write_nonce=<w> -c ts_zig.salt=<w> --materializations=none
buck2 build //measure/zig-toolchain:zig_tree_read_macos -c ts_zig.write_nonce=<w> -c ts_zig.salt=<w> -c ts_zig.read_nonce=r<i>-<w> --show-output
```

and the same without `_macos` for Linux. `<w>` is `w-<tree>-<seconds>`. Every build's summary line read `local: 0`:
the 48 Mac builds of the tables read `Commands: 1 (cached: 0, remote: 1, local: 0)` 47 times and
`Commands: 3 (cached: 0, remote: 3, local: 0)` once (the first read, which also built the reader); the Linux builds read
`Commands: 1 (cached: 0, remote: 1, local: 0)` 9 times, `Commands: 3 (cached: 0, remote: 3, local: 0)` once and
`Commands: 6 (cached: 0, remote: 6, local: 0)` once, the third tree's write included.
