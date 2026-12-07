# The mount provider service

The gRPC service a node's `mount-provider` interface serves: the job agent of the host asks it to make the tree of a job's layer or mount local before the job starts. The protocol is `crates/tierstore-trees-api/proto/tierstore/mount/v1/mount.proto`, package `tierstore.mount.v1`; every service, call, message, field and value named here is held to that file by a test of the crate. How to set the interface up is in [configuration](configuration.md#interface) and [operations](operations.md#the-mount-provider).

## The transport and the rules

The provider serves gRPC on the Unix socket `params.socket` of its interface; the job agent is given the socket by its operator (jobscheduler's agent takes it as `--mount-provider NAME=SOCKET`). The same service is answered on the same socket under its first name, `jobscheduler.provider.v1`, for agents that still call it so; the messages are the same bytes on the wire.

The file stands alone and grows only by additions: a field number is never reused or renumbered, a shipped field is never removed or given another meaning, and a provider ignores a field it does not know.

Every call is idempotent and names its source in full, so no call depends on the answer to an earlier one:

- Prepare of a source already prepared with the same ref succeeds, and with another ref is refused `FAILED_PRECONDITION`. It answers within 10 seconds and does its work in the background. A ref the provider cannot use is refused `INVALID_ARGUMENT` or `FAILED_PRECONDITION` with a reason of at most 256 bytes; any other failure is `UNAVAILABLE`, and the agent asks again.
- Mount answers once the tree can be opened (its files may still be filling: an open of one waits for it), or within 30 seconds `UNAVAILABLE`, and the agent asks again; a tree that will never be ready is refused `FAILED_PRECONDITION`.
- Release of a source the provider does not know succeeds, and so does one that arrives while the source's Prepare is still being answered. It answers within 5 seconds.
- Sweep is the agent's way to catch up after it lost its record of a run; the provider also keeps a lifetime for each source of its own.

## The service

`service MountProvider`:

- `rpc Prepare(PrepareRequest) returns (PrepareResponse)` begins making the tree of a source and answers at once.
- `rpc Mount(MountRequest) returns (MountResponse)` answers the directory of a prepared source once it can be opened.
- `rpc Release(ReleaseRequest) returns (ReleaseResponse)` gives up what the provider holds for a source.
- `rpc Sweep(SweepRequest) returns (SweepResponse)` releases every source of an agent except those of the runs it keeps.

## The messages

`message Source`, one source of one run (a layer or a mount of a job), named in full in every call:

- `string agent = 1`: the agent that asks, by the id its host registered under.
- `string run = 2`: the run, `js.` and the job's id.
- `uint32 index = 3`: the source's place in the job: its layers first, then its mounts, counted from 0.
- `uint64 attempt = 4`: the attempt of the run on this agent, 1 the first time and larger each time the agent is given the same job again; 0 is an agent that does not count attempts. Two attempts of one run are two sources: a late Release of an earlier attempt leaves a later attempt's tree in place.

`message PrepareRequest`:

- `Source source = 1`
- `string ref = 2`: what the job named, untouched: 1 to 1024 bytes of UTF-8 with no control character.
- `MountMode mode = 3`: how the job will use the tree.
- `string host = 4`: the host the agent runs on, by the id it registered under.

`message PrepareResponse` is empty: the work has begun.

`message MountRequest`:

- `Source source = 1`

`message MountResponse`:

- `string path = 1`: an absolute path of a directory on the host, beneath a mount root the operator lists to the agent; the agent opens it as any host path and never trusts its text.
- `uint64 prepare_ms = 2`: how long the provider took to prepare the source, in milliseconds of its clock; given exactly when `prepare_steps` is not empty.
- `repeated PrepareStep prepare_steps = 3`: the steps of that preparation in the order they were taken; empty when the provider does not time its preparations, or did not prepare the tree in this process.

`message PrepareStep`:

- `string name = 1`: the provider's name of the step: 1 to 32 bytes of lowercase ASCII letters and `_`.
- `uint64 ms = 2`: how long it took, in milliseconds of the provider's clock.

`message ReleaseRequest`:

- `Source source = 1`

`message ReleaseResponse` is empty: the source is given up.

`message SweepRequest`:

- `string agent = 1`: the agent, as in `Source`.
- `repeated string keep = 2`: the runs whose sources are kept.
- `repeated KeptAttempt keep_attempts = 3`: runs whose sources are kept only from an attempt on. A run named here is kept even if it is not in `keep`; an agent names it in `keep` too, for a provider that does not read this field. An attempt of 0 keeps every attempt of its run.

`message KeptAttempt`:

- `string run = 1`: the run, as in `Source`.
- `uint64 attempt = 2`: the earliest attempt of the run that is kept.

`message SweepResponse`:

- `uint32 released = 1`: how many sources were released.

## The mode of a tree

`enum MountMode`:

- `MOUNT_MODE_UNSPECIFIED = 0`: not given; read as read-only.
- `MOUNT_MODE_READ_ONLY = 1`: the job reads the tree and cannot write it (every layer, and a read-only mount).
- `MOUNT_MODE_READ_WRITE = 2`: the job's writes reach the tree.
- `MOUNT_MODE_COPY_ON_WRITE = 3`: the job may change the tree; its changes are its own and never reach the tree.
