//! The accounts as numbers, and their text on `/metricz`.

use crate::resource::Resource;

/// The family of the budget used of each resource.
pub const BUDGET: &str = "tierstore_resource_budget";
/// The family of what is held of each resource.
pub const HELD: &str = "tierstore_resource_held";
/// The family of what of `held` is in use.
pub const IN_USE: &str = "tierstore_resource_in_use";
/// The family of what of `held` is not in use.
pub const UNUSED: &str = "tierstore_resource_unused";
/// The family of the highest `in_use` seen.
pub const IN_USE_PEAK: &str = "tierstore_resource_in_use_peak";
/// The family of the requests that waited for a resource.
pub const WAITS: &str = "tierstore_resource_waits_total";
/// The family of the requests refused for want of a resource.
pub const REFUSALS: &str = "tierstore_resource_refusals_total";
/// The family of the carve-outs taken from a budget, by user.
pub const CARVED: &str = "tierstore_resource_carved";
/// The family of whether the sweep of each resource backs off.
pub const SWEEP_STUCK: &str = "tierstore_resource_sweep_stuck";

/// The numbers of one resource at one moment.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Row {
    /// The resource.
    pub resource: Resource,
    /// The budget used: the budget times this process's share, at most the process's own limit
    /// ([`Builder::process_limit`](crate::Builder::process_limit)), less the carve-outs.
    pub budget: u64,
    /// Where the budget was read.
    pub source: String,
    /// What is charged: reservations, leases and the external gauges.
    pub held: u64,
    /// What of `held` is in use.
    pub in_use: u64,
    /// `held` less `in_use`.
    pub unused: u64,
    /// The highest `in_use` seen.
    pub in_use_peak: u64,
    /// The requests that waited in the resource's queue
    /// ([`Manager::admit`](crate::Manager::admit)), each counted once, and those a holder that
    /// bounds its users itself noted ([`Manager::note_wait`](crate::Manager::note_wait)).
    pub waits: u64,
    /// The requests refused for want of the resource, by the manager or as a holder noted them
    /// ([`Manager::note_refusal`](crate::Manager::note_refusal)).
    pub refusals: u64,
    /// The carve-outs taken from the budget, all users.
    pub carved: u64,
    /// Whether the sweep backs off from the resource: its last pass freed nothing, and nothing
    /// that could change that has happened since.
    pub sweep_stuck: bool,
}

/// The numbers of every exported resource (one that has an adopter), in the order of
/// [`Resource::ALL`], and the carve-outs as `(resource, user, amount)`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Snapshot {
    /// One row per exported resource.
    pub rows: Vec<Row>,
    /// The carve-outs, ordered by resource and user.
    pub carves: Vec<(Resource, &'static str, u64)>,
}

impl Snapshot {
    /// The families of the accounts in the text format of `/metricz`, each sample labelled with
    /// its `resource` (and a carve-out with its `user`). A family with no sample is left out.
    pub fn render(&self) -> String {
        let mut text = String::new();
        self.family(
            &mut text,
            (BUDGET, "gauge"),
            "The budget of each resource: the limit read at start or set since, times this \
             process's share, less the carve-outs.",
            |row| row.budget,
        );
        text.push_str(&self.render_usage());
        if !self.carves.is_empty() {
            header(
                &mut text,
                CARVED,
                "gauge",
                "What is taken out of each budget for a user bounded by a constant.",
            );
            for (resource, user, n) in &self.carves {
                text.push_str(&format!(
                    "{CARVED}{{resource=\"{resource}\",user=\"{user}\"}} {n}\n"
                ));
            }
        }
        text
    }

    /// The families of [`Snapshot::render`] but the budget and the carve-outs: what is held, in
    /// use, unused, the peak, the waits, the refusals and the sweep's back-off. For a page that
    /// writes the budget family itself, with rows of resources this snapshot does not export.
    pub fn render_usage(&self) -> String {
        let mut text = String::new();
        self.family(
            &mut text,
            (HELD, "gauge"),
            "What is charged against each resource: reservations, leases and the gauges read at \
             this scrape.",
            |row| row.held,
        );
        self.family(
            &mut text,
            (IN_USE, "gauge"),
            "What of held cannot be let go. Exact for reservations and fixed leases (counted as \
             they change) and for the gauges read at this scrape; sampled at the last census for \
             items held only through a reference count.",
            |row| row.in_use,
        );
        self.family(
            &mut text,
            (UNUSED, "gauge"),
            "Held less in_use: what could be let go.",
            |row| row.unused,
        );
        self.family(
            &mut text,
            (IN_USE_PEAK, "gauge"),
            "The highest in_use seen since start: the exact part at each change, the sampled \
             part at each census, the gauges at each scrape.",
            |row| row.in_use_peak,
        );
        self.family(
            &mut text,
            (WAITS, "counter"),
            "The requests that waited for room in each resource.",
            |row| row.waits,
        );
        self.family(
            &mut text,
            (REFUSALS, "counter"),
            "The requests refused for want of each resource.",
            |row| row.refusals,
        );
        self.family(
            &mut text,
            (SWEEP_STUCK, "gauge"),
            "1 while the sweep of each resource backs off: its last pass let go of nothing, and \
             no release, item turning unused, budget change or new item has come since; else 0.",
            |row| u64::from(row.sweep_stuck),
        );
        text
    }

    /// Writes the family `name` of type `kind` with one sample per row, the value `value` of it.
    fn family(
        &self,
        text: &mut String,
        (name, kind): (&str, &str),
        help: &str,
        value: impl Fn(&Row) -> u64,
    ) {
        if self.rows.is_empty() {
            return;
        }
        header(text, name, kind, help);
        for row in &self.rows {
            text.push_str(&format!(
                "{name}{{resource=\"{}\"}} {}\n",
                row.resource,
                value(row)
            ));
        }
    }
}

/// Writes the `# HELP` and `# TYPE` lines of a family.
fn header(text: &mut String, name: &str, kind: &str, help: &str) {
    text.push_str(&format!("# HELP {name} {help}\n# TYPE {name} {kind}\n"));
}
