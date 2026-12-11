//! The class of a request to the store, which orders the queue of the requests waiting for a
//! connection (`slots.rs`): a place let go goes to a waiting request of the best class, the oldest
//! of that class first, and each class waits in a queue of its own bound, so a class's requests
//! never fill another's queue.
//!
//! A caller says the class of its requests by running them in [`RequestClass::scope`]: every
//! request a store sends from within it, on the task that runs it, takes its place as of that
//! class. A request sent outside any scope is [`RequestClass::Demand`], as every request was
//! before there were classes. A task spawned within a scope is outside it, unless the spawner
//! scopes the task's future again with [`RequestClass::current`].

use std::future::Future;

/// The class of a request to the store, best first: the order of the variants is the order in
/// which waiting requests take the places let go.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub enum RequestClass {
    /// A read of what a tree is (its list, its sidecar, its manifests, its roots), which the
    /// preparation of the tree or the open of a mount waits for before anything of the tree can
    /// be read.
    Metadata,
    /// A read a client waits for: a job's read of a file, an S3 client's request. A request sent
    /// outside any [`RequestClass::scope`] is of this class.
    #[default]
    Demand,
    /// A read the preparation of a tree makes ahead of the job: the location and the parts of the
    /// packs it fetches before they are opened.
    Prepare,
    /// A read no one waits for: a scrub, a promotion, a fill whose holder went away.
    Background,
}

impl RequestClass {
    /// Every class, best first.
    pub const ALL: [RequestClass; 4] = [
        RequestClass::Metadata,
        RequestClass::Demand,
        RequestClass::Prepare,
        RequestClass::Background,
    ];

    /// The class's name, as logs and errors say it.
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            RequestClass::Metadata => "metadata",
            RequestClass::Demand => "demand",
            RequestClass::Prepare => "prepare",
            RequestClass::Background => "background",
        }
    }

    /// Its place in [`RequestClass::ALL`].
    pub(super) fn rank(self) -> usize {
        self as usize
    }

    /// Runs `future` with every request it sends of this class (module docs). A scope within a
    /// scope sets the class of its own requests.
    pub async fn scope<F: Future>(self, future: F) -> F::Output {
        CLASS.scope(self, future).await
    }

    /// The class of the requests sent now, on this task: that of the innermost
    /// [`RequestClass::scope`] that runs it, or [`RequestClass::Demand`] outside any.
    #[must_use]
    pub fn current() -> RequestClass {
        CLASS.try_with(|class| *class).unwrap_or_default()
    }
}

impl std::fmt::Display for RequestClass {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.name())
    }
}

tokio::task_local! {
    static CLASS: RequestClass;
}

#[cfg(test)]
#[path = "class_tests.rs"]
mod tests;
