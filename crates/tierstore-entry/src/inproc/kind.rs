//! The open entries of an [`InProcStore`](super::InProcStore) as one kind of item on the manager's
//! list (`tierstore-limits`): not on the list yet.

/// A callback a test runs at the start of each let-go.
#[cfg(test)]
type BeforeLetGo = Box<dyn Fn() + Send + Sync>;

/// The open entries of one store, as the manager's sweep sees them.
#[derive(Default)]
pub(crate) struct OpenEntries {
    #[cfg(test)]
    before_let_go: std::sync::Mutex<Option<BeforeLetGo>>,
}

impl OpenEntries {
    /// Runs `f` at the start of each let-go.
    #[cfg(test)]
    pub(crate) fn before_let_go(&self, f: impl Fn() + Send + Sync + 'static) {
        *super::lock(&self.before_let_go) = Some(Box::new(f));
    }
}

impl std::fmt::Debug for OpenEntries {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("OpenEntries")
    }
}
