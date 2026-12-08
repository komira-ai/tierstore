# tierstore_cache

The local cache of the Mojo tierstore (`docs/design/mojo-tierstore.md`, section 2.3). It is written step by
step, in the order of that page's section 6; today it holds the sidecar of an entry of the cache's `obj/`
directory, read and written with komira's `json` package.

## The sidecar

`obj/<aa>/<bb>/<hex>` holds an object's bytes and `obj/<aa>/<bb>/<hex>.meta` its sidecar, one JSON object
(`docs/stored-formats.md`, "Cache sidecar"). `parse_sidecar` reads it and `Sidecar.to_json` writes it, byte for
byte as the Rust release does, so a cache directory either release wrote reads the same in the other.

<!-- mojo-hidden from std.testing import assert_equal, assert_true -->
```mojo
from tierstore_cache import Origin, Sidecar, parse_sidecar

var text = String('{"key":"models/a.bin","size":5,"sha256":"2c","tag":"2c","modified":1790000000000}')
var sidecar = parse_sidecar(text)
assert_equal(sidecar.key, "models/a.bin")
assert_equal(sidecar.size, UInt64(5))
assert_true(sidecar.origin == Origin.OBJECT)
assert_equal(sidecar.to_json(), text)
```

An entry cut out of a pack says so, and a later release's member is ignored:

<!-- mojo-hidden from std.testing import assert_equal -->
```mojo
from tierstore_cache import Origin, Sidecar, parse_sidecar

var span = Sidecar(String("k"), UInt64(1), String("h"), String("t"), UInt64(2), Origin.SPAN)
var text = span.to_json()
assert_equal(text, '{"key":"k","size":1,"sha256":"h","tag":"t","modified":2,"origin":"span"}')
var newer = String('{"key":"k","size":1,"sha256":"h","tag":"t","modified":2,"origin":"span","added_later":true}')
assert_equal(parse_sidecar(newer).to_json(), text)
```

A sidecar the Rust release would not read is refused, naming why:

<!-- mojo-hidden from std.testing import assert_equal -->
```mojo
from tierstore_cache import parse_sidecar

var message = String()
try:
    _ = parse_sidecar('{"key":"k","bytes":5,"sha256":"h","tag":"t","modified":7}')
except e:
    message = String(e)
assert_equal(message, "SidecarError: missing field `size`")
```

## Build files

`BUCK` builds the package with komira's `mojo_library`; komira is the git external cell `komira` (`.buckconfig`).
`buck2 build //src/tierstore_cache:tierstore_cache` runs every test of `tests/` and the examples above, and makes
the package only when they all pass. `tests/test_sidecar_fixture.mojo` reads the Rust release's sidecar fixtures,
`crates/tierstore/tests/stored_formats/fixtures/cache_sidecar*.json`, staged at their path by `test_data`.
