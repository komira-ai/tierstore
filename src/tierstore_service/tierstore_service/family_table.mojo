# =============================================================================
# family_table.mojo: the families of a `/metricz` page, as they are made.
#
# `FamilyTable` holds komira `metrics` families (`Family`) in the order they
# are added: a page renders them in that order (metricz.mojo). The modules
# families_*.mojo add one block each, a family a call:
#
#   t.counter(name, help, labels)
#   t.gauge(name, help, labels)
#   t.histogram(name, help, bounds, labels)
#
# `labels` is `name=value,value;name=...`: each label in the order its
# sample lines write it, with the fixed set of values it takes, or none after
# `=` for a label that takes any value (a mount's id, an endpoint, a
# resource). Empty, the family is unlabelled.
#
# BOUNDED BY CONSTRUCTION. Each family is made with the most series it can
# hold: the product of its labels' numbers of values, a label of no fixed
# set counted as `OPEN_LABEL_VALUES`. Nothing grows past it (komira's
# `Family` refuses a series past its bound, `SERIES_FULL`).
#
# THE SERIES AT START. A counter or a gauge whose labels all have fixed sets
# (an unlabelled one too) has its every series made at zero when it is
# added, as the Rust release renders them before anything is counted; so
# does an unlabelled histogram. A labelled histogram, and a family with a
# label of no fixed set, has a series once something is counted into it.
# =============================================================================

from containers.slab import Slab
from metrics.family import Family
from metrics.text_format import MetricKind, MetricsTextError

comptime OPEN_LABEL_VALUES = 64
"""The most values a label of no fixed set takes on one page: the Rust
release reports at most 64 mounts, and a node has fewer endpoints, resources
and users of a resource than that."""


def upstream_seconds_bounds() -> List[Float64]:
    """The bounds, in seconds, of the histograms of the upstream's requests
    and connections (the Rust release's `REQUEST_BOUNDS`,
    crates/objstore-s3/src/s3/timed.rs)."""
    return [
        0.001, 0.002, 0.003, 0.005, 0.007, 0.01, 0.015, 0.02, 0.025, 0.05,
        0.1, 0.25, 0.5, 1.0, 2.5, 5.0, 10.0, 30.0, 60.0,
    ]


def prepare_seconds_bounds() -> List[Float64]:
    """The bounds, in seconds, of the histograms of a preparation and its
    steps (the Rust release's server/local_cache/prepare_times.rs)."""
    return [
        0.001, 0.002, 0.005, 0.01, 0.025, 0.05, 0.1, 0.25, 0.5, 1.0, 2.5, 5.0,
        10.0, 30.0, 60.0,
    ]


def start_seconds_bounds() -> List[Float64]:
    """The bounds, in seconds, of the time from a request to its start and of
    the outbox's copies (the Rust release's server/local_cache/starts.rs and
    server/outbox/node/counted.rs)."""
    return [
        0.005, 0.01, 0.025, 0.05, 0.1, 0.2, 0.5, 1.0, 2.5, 5.0, 10.0, 30.0,
        60.0, 120.0, 300.0, 900.0,
    ]


def fs_seconds_bounds() -> List[Float64]:
    """The bounds, in seconds, of the histograms of the mount: attaches,
    opens, requests, runs and commits (the Rust release's
    server/local_cache/attaches.rs)."""
    return [
        0.001, 0.002, 0.005, 0.01, 0.025, 0.05, 0.1, 0.25, 0.5, 1.0, 2.5, 5.0,
        10.0, 30.0, 60.0, 300.0,
    ]


struct _Labels(Movable):
    """The labels of a family, read from its `labels` text (module header)."""

    var names: List[String]
    var values: List[List[String]]
    """The fixed set of each label, in order; empty for a label of no fixed
    set."""

    def __init__(out self, spec: StaticString):
        self.names = List[String]()
        self.values = List[List[String]]()
        if spec.byte_length() == 0:
            return
        for part in spec.split(";"):
            var label = String(part)
            var eq = label.find("=").or_else(-1)
            self.names.append(String(label[byte=0:eq]))
            var fixed = List[String]()
            var rest = String(label[byte = eq + 1 :])
            if rest.byte_length() > 0:
                for value in rest.split(","):
                    fixed.append(String(value))
            self.values.append(fixed^)

    def all_fixed(self) -> Bool:
        """Whether every label has a fixed set of values."""
        for i in range(len(self.values)):
            if len(self.values[i]) == 0:
                return False
        return True

    def max_series(self) -> Int:
        """The most series of a family with these labels (module header)."""
        var most = 1
        for i in range(len(self.values)):
            var count = len(self.values[i])
            most *= count if count > 0 else OPEN_LABEL_VALUES
        return most

    def every_series(self) -> List[List[String]]:
        """Every set of label values, the first label slowest. Only for labels
        that all have fixed sets."""
        var out = List[List[String]]()
        out.append(List[String]())
        for i in range(len(self.values)):
            var longer = List[List[String]]()
            for head in out:
                for value in self.values[i]:
                    var next = head.copy()
                    next.append(value.copy())
                    longer.append(next^)
            out = longer^
        return out^


struct FamilyTable(Movable):
    """The families of a page, in the order they were added (module
    header)."""

    var families: Slab[Family]
    var names: List[String]
    """The name of each family, at its index in `families`."""

    def __init__(out self):
        self.families = Slab[Family]()
        self.names = List[String]()

    def counter(mut self, name: StaticString, help: StaticString, labels: StaticString = "") raises MetricsTextError:
        """Adds the counter `name` (module header)."""
        self._add(MetricKind.COUNTER, name, help, List[Float64](), labels)

    def gauge(mut self, name: StaticString, help: StaticString, labels: StaticString = "") raises MetricsTextError:
        """Adds the gauge `name` (module header)."""
        self._add(MetricKind.GAUGE, name, help, List[Float64](), labels)

    def histogram(
        mut self, name: StaticString, help: StaticString, var bounds: List[Float64], labels: StaticString = ""
    ) raises MetricsTextError:
        """Adds the histogram `name`, counting into the buckets of `bounds`
        (module header)."""
        self._add(MetricKind.HISTOGRAM, name, help, bounds^, labels)

    def _add(
        mut self,
        kind: MetricKind,
        name: StaticString,
        help: StaticString,
        var bounds: List[Float64],
        labels: StaticString,
    ) raises MetricsTextError:
        var parsed = _Labels(labels)
        var family = Family(kind, String(name), String(help), parsed.names.copy(), bounds^, parsed.max_series())
        var at_start = parsed.all_fixed() and (kind != MetricKind.HISTOGRAM or len(parsed.names) == 0)
        if at_start:
            for values in parsed.every_series():
                _ = family.series(values)
        self.families.append(family^)
        self.names.append(String(name))
