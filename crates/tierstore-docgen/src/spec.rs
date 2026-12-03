//! The selection: what the pages show, held to the code. Each name here is looked up in the file
//! it is given with, and each call a path claims is looked for in the code; the words of the pages
//! are the code's own (doc comments, help, `.proto` comments). What this file says in its own words
//! is short: the S3 name of each handler, the shape of its request, and the words on an arrow of a
//! diagram that is not a call.

/// The source tree of the `tierstore` crate.
const SERVER: &str = "crates/tierstore/src/server";

/// The S3 front: the function that answers every request, and what it calls.
pub(crate) struct Front {
    /// The file of the dispatching function.
    pub(crate) file: &'static str,
    /// The dispatching function.
    pub(crate) dispatch: &'static str,
    /// The constant that lists the query parameters the front reads, in `file`.
    pub(crate) parameters: &'static str,
    /// The S3 operations, in the order of the page.
    pub(crate) operations: &'static [Operation],
    /// The methods `dispatch` calls on every request (or on every one of a kind) that are no
    /// operation of their own, each with its file in the server's source tree.
    pub(crate) steps: &'static [(&'static str, &'static str)],
}

/// An S3 operation the front answers.
pub(crate) struct Operation {
    /// The operation's names in the S3 API.
    pub(crate) name: &'static str,
    /// The shape of its request.
    pub(crate) request: &'static str,
    /// The method of the server that answers it, as `Server::name`.
    pub(crate) handler: &'static str,
    /// The file that holds the handler, in the server's source tree.
    pub(crate) file: &'static str,
}

/// The S3 front of `tierstore`.
pub(crate) const FRONT: Front = Front {
    file: "crates/tierstore/src/server/ops.rs",
    dispatch: "Server::dispatch",
    parameters: "SUPPORTED",
    operations: &[
        op("ListBuckets", "GET /", "list_buckets", "bucket.rs"),
        op(
            "CreateBucket",
            "PUT /{bucket}",
            "create_bucket",
            "bucket.rs",
        ),
        op("HeadBucket", "HEAD /{bucket}", "head_bucket", "bucket.rs"),
        op(
            "DeleteBucket",
            "DELETE /{bucket}",
            "delete_bucket",
            "bucket.rs",
        ),
        op(
            "GetBucketLocation, and the reads of the settings no bucket here has (GetBucketVersioning and others)",
            "GET /{bucket}?{setting}",
            "setting",
            "bucket.rs",
        ),
        op(
            "ListObjects and ListObjectsV2",
            "GET /{bucket}",
            "list_objects",
            "ops.rs",
        ),
        op(
            "ListObjectVersions",
            "GET /{bucket}?versions",
            "list_versions",
            "ops.rs",
        ),
        op(
            "ListMultipartUploads",
            "GET /{bucket}?uploads",
            "list_uploads",
            "ops.rs",
        ),
        op("GetObject", "GET /{bucket}/{key}", "get_object", "ops.rs"),
        op(
            "HeadObject",
            "HEAD /{bucket}/{key}",
            "head_object",
            "ops.rs",
        ),
        op("PutObject", "PUT /{bucket}/{key}", "put_streamed", "ops.rs"),
        op(
            "PutObject of a pin index entry",
            "PUT /{bucket}/{key} where the key is pins/{kind}/{hex}",
            "pin_write",
            "ops/pins.rs",
        ),
        op(
            "CopyObject and UploadPartCopy",
            "PUT /{bucket}/{key} with x-amz-copy-source",
            "copy",
            "ops/copy.rs",
        ),
        op(
            "DeleteObject",
            "DELETE /{bucket}/{key}",
            "delete_object",
            "ops.rs",
        ),
        op(
            "DeleteObjects",
            "POST /{bucket}?delete",
            "delete_objects",
            "delete_objects.rs",
        ),
        op(
            "CreateMultipartUpload",
            "POST /{bucket}/{key}?uploads",
            "start_upload",
            "ops.rs",
        ),
        op(
            "UploadPart",
            "PUT /{bucket}/{key}?partNumber={n}&uploadId={id}",
            "upload_part",
            "ops.rs",
        ),
        op(
            "ListParts",
            "GET /{bucket}/{key}?uploadId={id}",
            "list_parts",
            "ops.rs",
        ),
        op(
            "CompleteMultipartUpload",
            "POST /{bucket}/{key}?uploadId={id}",
            "complete_upload",
            "ops/conditional.rs",
        ),
        op(
            "AbortMultipartUpload",
            "DELETE /{bucket}/{key}?uploadId={id}",
            "abort_upload",
            "ops.rs",
        ),
    ],
    steps: &[
        ("Server::counted_put", "front_counts.rs"),
        ("Server::refuse_placed_write", "ops/placed.rs"),
        ("Server::whole_body", "bounds.rs"),
    ],
};

/// An [`Operation`] whose handler is the server's method `handler`, in `file` of the server's
/// source tree.
const fn op(
    name: &'static str,
    request: &'static str,
    handler: &'static str,
    file: &'static str,
) -> Operation {
    Operation {
        name,
        request,
        handler,
        file,
    }
}

/// A `.proto` service of tierstore.
pub(crate) struct Proto {
    /// The page.
    pub(crate) page: &'static str,
    /// The title of the page.
    pub(crate) title: &'static str,
    /// The directory the imports of the file are found from.
    pub(crate) include: &'static str,
    /// The file, from `include`.
    pub(crate) file: &'static str,
}

/// The mount provider service `tierstore` serves on a node.
pub(crate) const MOUNT_PROVIDER: Proto = Proto {
    page: "mount-provider",
    title: "The mount provider service (gRPC)",
    include: "crates/tierstore-trees-api/proto",
    file: "jobscheduler/provider/v1/provider.proto",
};

/// The crates whose public items are listed: the interfaces between the parts of tierstore.
pub(crate) const API_CRATES: &[&str] = &[
    "tierstore-trees-api",
    "tierstore-fetch-api",
    "tierstore-store-api",
];

/// A verb of `tierstore` that the binary reads by hand, not with clap.
pub(crate) struct HandVerb {
    /// The verb.
    pub(crate) verb: &'static str,
    /// The file whose doc comment (`//!`) describes it.
    pub(crate) file: &'static str,
    /// The enum, in `file`, whose variants are the verb's steps (its first argument).
    pub(crate) steps: Option<&'static str>,
}

/// The verbs read by hand.
pub(crate) const HAND_VERBS: &[HandVerb] = &[
    HandVerb {
        verb: "update-hook",
        file: "crates/tierstore/src/server/update_hook/args.rs",
        steps: Some("Step"),
    },
    HandVerb {
        verb: "config-hook",
        file: "crates/tierstore/src/server/update_hook/config_hook/mod.rs",
        steps: None,
    },
    HandVerb {
        verb: "fs",
        file: "crates/tierstore/src/server/verbs/fs.rs",
        steps: None,
    },
];

/// A page of paths through the code.
pub(crate) struct WalkPage {
    /// The page.
    pub(crate) page: &'static str,
    /// The title of the page.
    pub(crate) title: &'static str,
    /// The first paragraph: what the page shows.
    pub(crate) about: &'static str,
    /// The paths.
    pub(crate) walks: &'static [Walk],
}

/// A path through the code: what starts it, then its steps.
pub(crate) struct Walk {
    /// The heading of the path.
    pub(crate) title: &'static str,
    /// Who starts it, the first participant of the diagram.
    pub(crate) starter: &'static str,
    /// The steps, in the order they run.
    pub(crate) steps: &'static [Step],
}

/// A step of a path: a function, and how the path reaches it.
#[derive(Clone, Copy)]
pub(crate) struct Step {
    /// The file of the function.
    pub(crate) file: &'static str,
    /// The function, `Type::name` or `name`.
    pub(crate) function: &'static str,
    /// The participant the step is drawn in; the function's type (or file) when `None`.
    pub(crate) actor: Option<&'static str>,
    /// How the path gets here.
    pub(crate) how: How,
}

/// How a path gets to a step.
#[derive(Clone, Copy)]
pub(crate) enum How {
    /// A function of an earlier step calls it (checked in the code).
    Calls,
    /// Something that is not a call carries the path, in these words (a message, a request, the
    /// start of another process), from the participant named, or from the step before (from the
    /// starter, for the first step).
    Then(&'static str, Option<&'static str>),
}

/// A step that a function of an earlier step calls.
const fn call(file: &'static str, function: &'static str) -> Step {
    Step {
        file,
        function,
        actor: None,
        how: How::Calls,
    }
}

/// A step `actor` takes, called by an earlier step of the same actor.
const fn call_in(actor: &'static str, file: &'static str, function: &'static str) -> Step {
    Step {
        file,
        function,
        actor: Some(actor),
        how: How::Calls,
    }
}

/// A step `actor` takes, reached from the step before by what `words` say.
const fn then(
    actor: &'static str,
    words: &'static str,
    file: &'static str,
    function: &'static str,
) -> Step {
    Step {
        file,
        function,
        actor: Some(actor),
        how: How::Then(words, None),
    }
}

/// A step the hook takes, run by the host updater as `words` say.
const fn hook(words: &'static str, file: &'static str, function: &'static str) -> Step {
    Step {
        file,
        function,
        actor: Some(HOOK),
        how: How::Then(words, Some(UPDATER)),
    }
}

/// The front's first steps of every request, from the connection to the dispatch.
const FRONT_STEPS: [Step; 4] = [
    call("crates/tierstore/src/server/mod.rs", "Server::handle_on"),
    call("crates/tierstore/src/server/mod.rs", "Server::respond"),
    call("crates/tierstore/src/server/ops.rs", "Server::dispatch"),
    call("crates/tierstore/src/server/ops.rs", "Server::get_object"),
];

/// The arrival of a GET at the front.
const GET: Step = Step {
    file: "crates/tierstore/src/server/mod.rs",
    function: "Server::connection",
    actor: None,
    how: How::Then("GET /{bucket}/{key}", None),
};

/// The paths of a request through a storage node, `tierstore` with a hot and a cold tier.
pub(crate) const REQUEST_PATHS: WalkPage = WalkPage {
    page: "request-paths",
    title: "The path of a request",
    about: "The functions an S3 request runs through on a storage node (a hot tier on the node's disk, a cold tier in an S3 store), from the connection to the tier that answers, drawn from the code: a solid arrow is a call the caller's body makes, a dashed one is what carries the request where there is no call.",
    walks: &[
        Walk {
            title: "GET of an object the hot tier holds",
            starter: "S3 client",
            steps: &[
                GET,
                FRONT_STEPS[0],
                FRONT_STEPS[1],
                FRONT_STEPS[2],
                FRONT_STEPS[3],
                call("crates/tierstore/src/server/ops.rs", "Server::read_object"),
                call("crates/tierstore/src/tiered.rs", "Proxy::open_read"),
                call("crates/tierstore/src/tiered/read.rs", "Inner::open_object"),
                call("crates/tierstore/src/dir.rs", "DirBackend::open_read"),
            ],
        },
        Walk {
            title: "GET of an object only the cold tier holds",
            starter: "S3 client",
            steps: &[
                GET,
                FRONT_STEPS[0],
                FRONT_STEPS[1],
                FRONT_STEPS[2],
                FRONT_STEPS[3],
                call("crates/tierstore/src/server/ops.rs", "Server::read_object"),
                call("crates/tierstore/src/tiered.rs", "Proxy::open_read"),
                call("crates/tierstore/src/tiered/read.rs", "Inner::open_object"),
                call("crates/tierstore/src/dir.rs", "DirBackend::open_read"),
                call(
                    "crates/tierstore/src/tiered/mark_reads.rs",
                    "Inner::miss_read",
                ),
                call("crates/tierstore/src/tiered/read.rs", "Inner::cold_open"),
                call("crates/tierstore/src/s3.rs", "S3Backend::open_read"),
                call(
                    "crates/tierstore/src/tiered/mark_reads.rs",
                    "Inner::ask_copy_back_of",
                ),
            ],
        },
        Walk {
            title: "PUT of an object",
            starter: "S3 client",
            steps: &[
                Step {
                    how: How::Then("PUT /{bucket}/{key}", None),
                    ..GET
                },
                FRONT_STEPS[0],
                FRONT_STEPS[1],
                FRONT_STEPS[2],
                call("crates/tierstore/src/server/ops.rs", "Server::put_streamed"),
                call(
                    "crates/tierstore/src/backend.rs",
                    "Backend::put_stream_digested",
                ),
                call(
                    "crates/tierstore/src/tiered.rs",
                    "Proxy::put_stream_replacing",
                ),
                call(
                    "crates/tierstore/src/tiered/plain_put.rs",
                    "Inner::put_replacing",
                ),
                call("crates/tierstore/src/tiered/pause.rs", "Inner::route_write"),
                call(
                    "crates/tierstore/src/tiered/plain_put.rs",
                    "Inner::put_plain",
                ),
                call(
                    "crates/tierstore/src/tiered/plain_put.rs",
                    "Inner::put_new_stream",
                ),
                call(
                    "crates/tierstore/src/tiered/marked_put.rs",
                    "Inner::land_marked",
                ),
                call("crates/tierstore/src/server/ops/landed.rs", "answer_put"),
            ],
        },
    ],
};

/// The old instance, the new one and the hook, as the hand-over's participants.
const OLD: &str = "old instance";
/// The instance that takes the sockets.
const NEW: &str = "new instance";
/// The update hook, `tierstore update-hook`, run by the host updater.
const HOOK: &str = "update hook";
/// The host updater, which runs the hook's steps.
const UPDATER: &str = "host updater";

/// The hand-over of a Linux node: the sockets of the instance that serves pass to the next.
pub(crate) const HANDOVER: WalkPage = WalkPage {
    page: "handover",
    title: "The hand-over",
    about: "How a Linux node moves from one release of tierstore to the next without closing its listening sockets: the update hook starts the other instance, which takes the sockets from the one that serves over the hand-off control socket; the one that served drains and exits. Drawn from the code: a solid arrow is a call the caller's body makes, a dashed one is a message on the control socket or a step of the host updater.",
    walks: &[Walk {
        title: "An update of the release on a Linux node",
        starter: UPDATER,
        steps: &[
            hook(
                "update-hook cutover",
                "crates/tierstore/src/server/update_hook/systemd/cutover.rs",
                "cutover",
            ),
            then(
                NEW,
                "the unit of the other instance starts",
                "crates/tierstore/src/server/cli_serve.rs",
                "run_handing",
            ),
            call_in(
                NEW,
                "crates/tierstore/src/server/cli_serve.rs",
                "bind_fronts",
            ),
            call_in(NEW, "crates/tierstore/src/server/handoff/take.rs", "take"),
            call_in(
                NEW,
                "crates/tierstore/src/server/handoff/take.rs",
                "take_as",
            ),
            call_in(
                NEW,
                "crates/tierstore/src/server/handoff/take.rs",
                "exchange",
            ),
            call_in(
                NEW,
                "crates/tierstore/src/server/handoff/take.rs",
                "offer_of",
            ),
            then(
                OLD,
                "take 1 and ready, on the control socket",
                "crates/tierstore/src/server/handoff/offer.rs",
                "Offer::session",
            ),
            call_in(
                OLD,
                "crates/tierstore/src/server/handoff/offer.rs",
                "Offer::converse",
            ),
            then(
                NEW,
                "offer, with the listening sockets",
                "crates/tierstore/src/server/handoff/take.rs",
                "Offered::answer",
            ),
            then(
                OLD,
                "ack",
                "crates/tierstore/src/server/handoff/offer.rs",
                "awaits_ready",
            ),
            then(
                NEW,
                "done",
                "crates/tierstore/src/server/handoff/take.rs",
                "Ready::send_keeping",
            ),
            then(
                OLD,
                "ready",
                "crates/tierstore/src/server/handoff/offer.rs",
                "Offer::hand",
            ),
            then(
                OLD,
                "the sockets are taken: the instance drains and exits",
                "crates/tierstore/src/server/cli_serve.rs",
                "stopped_by",
            ),
            hook(
                "update-hook verify",
                "crates/tierstore/src/server/update_hook/systemd/verify.rs",
                "verify",
            ),
            hook(
                "update-hook cleanup",
                "crates/tierstore/src/server/update_hook/systemd/cleanup.rs",
                "cleanup",
            ),
        ],
    }],
};

/// The pages of paths.
pub(crate) const WALK_PAGES: &[&WalkPage] = &[&REQUEST_PATHS, &HANDOVER];

/// The file of the server's source tree whose name is `file`.
pub(crate) fn server_file(file: &str) -> String {
    format!("{SERVER}/{file}")
}

#[cfg(test)]
#[path = "spec_tests.rs"]
mod tests;
