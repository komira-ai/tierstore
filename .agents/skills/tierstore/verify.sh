#!/bin/sh
# Runs the steps of SKILL.md against a local tierstore and exits 1 at the first answer that is not
# the one SKILL.md says, 2 for flags it cannot use, and 0 when every step gave its answer.
#
#   sh verify.sh --tierstore PATH --scratch DIR [--curl PATH] [--busybox PATH]
#
# --tierstore  the tierstore binary to check (needed).
# --scratch    a directory that does not exist yet (needed): the script makes it and writes every
#              file there (key, configuration, tiers, logs); it deletes nothing, so remove it after.
# --curl       the curl to sign requests with (7.75 or later, for --aws-sigv4); by default `curl`.
# --busybox    a busybox binary: its applets are linked into DIR/bin and that directory is the only
#              PATH, for a machine that has no other utilities.
#
# Two nodes listen on 127.0.0.1 on ports the system picks; the script reads each node's address from
# its start line. Every wait is a loop of at most 600 sleeps of 0.1 s for an answer, never a check of
# how long something took. Each step prints `ok <step>`, or `FAIL <step>: <want> / <got>`.

set -eu

TS=""
SCRATCH=""
CURL="curl"
BB=""

usage() {
    printf 'verify.sh: %s\n' "$1" >&2
    printf 'usage: sh verify.sh --tierstore PATH --scratch DIR [--curl PATH] [--busybox PATH]\n' >&2
    exit 2
}

while [ $# -gt 0 ]; do
    case "$1" in
        --tierstore) [ $# -ge 2 ] || usage "--tierstore needs a path"; TS="$2"; shift 2 ;;
        --scratch) [ $# -ge 2 ] || usage "--scratch needs a path"; SCRATCH="$2"; shift 2 ;;
        --curl) [ $# -ge 2 ] || usage "--curl needs a path"; CURL="$2"; shift 2 ;;
        --busybox) [ $# -ge 2 ] || usage "--busybox needs a path"; BB="$2"; shift 2 ;;
        *) usage "unknown argument: $1" ;;
    esac
done
[ -n "$TS" ] || usage "--tierstore is needed"
[ -n "$SCRATCH" ] || usage "--scratch is needed"

# Absolute paths, so that nothing depends on the directory the script runs in.
HERE="$(pwd)"
absolute() {
    case "$1" in
        /*) printf '%s' "$1" ;;
        */*) printf '%s/%s' "$HERE" "$1" ;;
        *) printf '%s' "$1" ;; # a bare name is looked up in PATH
    esac
}
TS="$(absolute "$TS")"
CURL="$(absolute "$CURL")"
case "$SCRATCH" in /*) ;; *) SCRATCH="$HERE/$SCRATCH" ;; esac

if [ -e "$SCRATCH" ]; then usage "--scratch $SCRATCH exists already"; fi
if [ -n "$BB" ]; then
    case "$BB" in /*) ;; *) BB="$HERE/$BB" ;; esac
    "$BB" mkdir -p "$SCRATCH/bin"
    "$BB" --install -s "$SCRATCH/bin"
    PATH="$SCRATCH/bin"
    export PATH
else
    mkdir -p "$SCRATCH/bin"
fi

PIDS=""
cleanup() {
    for pid in $PIDS; do
        kill "$pid" 2>/dev/null || true
    done
}
trap cleanup EXIT

ok() { printf 'ok %s\n' "$1"; }
fail() {
    printf 'FAIL %s: want %s / got %s\n' "$1" "$2" "$3"
    exit 1
}

# The key the front accepts, and a secret it does not.
ID="AKIDEXAMPLE"
SECRET="example-secret-change-me"
REGION="us-east-1"
BUCKET="tierstore"
KEY="cas/hello.txt"

# curl with SigV4 (`-q` first: no ~/.curlrc is read). The payload hash header is signed with the
# rest; UNSIGNED-PAYLOAD is one of the values the front accepts.
s3() {
    user="$1"
    shift
    "$CURL" -q -sS --aws-sigv4 "aws:amz:$REGION:s3" --user "$user" \
        -H "x-amz-content-sha256: UNSIGNED-PAYLOAD" "$@"
}

# The value of the first sample line (not a `# TYPE` or `# HELP` line) of the metrics page $1 that
# starts with $2 (a name and its labels), or nothing.
metric() {
    grep -v '^#' "$1" | grep -F "$2 " | sed -n '1s/.* //p'
}

# Starts a node of the file $1 with its stdout and stderr in $2 and waits for its start line (on
# stdout); sets NODE (the pid) and ADDR (the first address it listens on).
start() {
    "$TS" --config "$1" >"$2" 2>&1 &
    NODE=$!
    PIDS="$PIDS $NODE"
    i=0
    while ! grep -q ' listen=' "$2"; do
        if ! kill -0 "$NODE" 2>/dev/null; then
            fail "start $1" "a start line" "the process exited: $(cat "$2")"
        fi
        i=$((i + 1))
        [ "$i" -le 600 ] || fail "start $1" "a start line" "none after 600 waits: $(cat "$2")"
        sleep 0.1
    done
    ADDR="$(sed -n 's/^.* listen=\([^ ,]*\).*$/\1/p' "$2" | sed -n 1p)"
    [ -n "$ADDR" ] || fail "start $1" "listen=<address>" "$(cat "$2")"
}

# Waits until GET /readyz on ADDR answers 200 with a text starting with `ready`.
ready() {
    i=0
    while :; do
        code="$("$CURL" -q -sS -o "$SCRATCH/readyz" -w '%{http_code}' "http://$ADDR/readyz" || true)"
        if [ "$code" = "200" ] && grep -q '^ready' "$SCRATCH/readyz"; then
            return 0
        fi
        i=$((i + 1))
        [ "$i" -le 600 ] || fail "readyz $1" "200 ready" "$code $(cat "$SCRATCH/readyz" 2>/dev/null || true)"
        sleep 0.1
    done
}

# Stops the node NODE with SIGTERM and checks that it drains and exits 0.
stop() {
    kill "$NODE"
    if wait "$NODE"; then status=0; else status=$?; fi
    [ "$status" -eq 0 ] || fail "stop $1" "exit status 0" "$status"
    ok "stop $1 (exit 0)"
}

# --- Configure a storage node -------------------------------------------------------------------

mkdir -p "$SCRATCH/hot" "$SCRATCH/cold"
printf '%s\n%s\n' "$ID" "$SECRET" >"$SCRATCH/access.key"
chmod 0600 "$SCRATCH/access.key"

storage_file() {
    cat <<EOF
[[interface]]
type   = "s3"
params = { addresses = ["127.0.0.1:0"] }

[server]
proxy_id        = "tierstore-1"
bucket          = "$BUCKET"
access_key_file = "$SCRATCH/access.key"

[hot_store]
kind   = "dir"
path   = "$SCRATCH/hot"
$1

[cold_store]
kind = "dir"
path = "$SCRATCH/cold"
EOF
}
storage_file 'budget = "1GiB"' >"$SCRATCH/storage.toml"

if "$TS" --config "$SCRATCH/storage.toml" --check-config >"$SCRATCH/check.out" 2>&1; then
    [ ! -s "$SCRATCH/check.out" ] || fail "check-config" "no output" "$(cat "$SCRATCH/check.out")"
    ok "check-config of the storage node (exit 0, silent)"
else
    fail "check-config" "exit 0" "exit $? $(cat "$SCRATCH/check.out")"
fi

# `--check-config` of the file $1 exits 2 with $3 in its message (step $2).
refused() {
    if "$TS" --config "$1" --check-config >"$SCRATCH/check.out" 2>&1; then
        status=0
    else
        status=$?
    fi
    [ "$status" -eq 2 ] || fail "$2" "exit 2" "exit $status $(cat "$SCRATCH/check.out")"
    grep -qF "$3" "$SCRATCH/check.out" || fail "$2" "$3" "$(cat "$SCRATCH/check.out")"
    ok "$2 (exit 2, $3)"
}

storage_file '' >"$SCRATCH/no-budget.toml"
refused "$SCRATCH/no-budget.toml" "check-config without hot_store.budget" 'hot_store.budget: it is needed'

sed '/^\[cold_store\]/,$d' "$SCRATCH/storage.toml" >"$SCRATCH/no-cold.toml"
refused "$SCRATCH/no-cold.toml" "check-config without [cold_store]" 'the file needs [cold_store]'

chmod 0644 "$SCRATCH/access.key"
refused "$SCRATCH/storage.toml" "check-config of a key file others can read" 'others can read it; make it mode 0600'
chmod 0600 "$SCRATCH/access.key"

# --- Start it, put and get through the S3 front ---------------------------------------------------

start "$SCRATCH/storage.toml" "$SCRATCH/storage.log"
STORAGE="$NODE"
STORAGE_ADDR="$ADDR"
ok "start of the storage node (listen=$STORAGE_ADDR)"
ready storage
ok "readyz of the storage node"

URL="http://$STORAGE_ADDR/$BUCKET"
printf 'hello from verify.sh\n' >"$SCRATCH/hello.txt"

code="$(s3 "$ID:$SECRET" -T "$SCRATCH/hello.txt" -o "$SCRATCH/put.out" -w '%{http_code}' "$URL/$KEY" || true)"
[ "$code" = "200" ] || fail "put" "200" "$code $(cat "$SCRATCH/put.out")"
ok "put $KEY (200)"

code="$(s3 "$ID:$SECRET" -o "$SCRATCH/got.txt" -w '%{http_code}' "$URL/$KEY" || true)"
[ "$code" = "200" ] || fail "get" "200" "$code $(cat "$SCRATCH/got.txt")"
cmp -s "$SCRATCH/hello.txt" "$SCRATCH/got.txt" || fail "get" "the bytes put" "$(cat "$SCRATCH/got.txt")"
ok "get $KEY (200, the same bytes)"

code="$(s3 "$ID:$SECRET" -o "$SCRATCH/missing.out" -w '%{http_code}' "$URL/cas/missing.txt" || true)"
[ "$code" = "404" ] || fail "get of a missing key" "404" "$code"
grep -qF '<Code>NoSuchKey</Code>' "$SCRATCH/missing.out" ||
    fail "get of a missing key" "NoSuchKey" "$(cat "$SCRATCH/missing.out")"
ok "get of a missing key (404 NoSuchKey)"

code="$(s3 "$ID:not-the-secret" -o "$SCRATCH/wrong.out" -w '%{http_code}' "$URL/$KEY" || true)"
[ "$code" = "403" ] || fail "get with a wrong secret" "403" "$code"
grep -qF '<Code>SignatureDoesNotMatch</Code>' "$SCRATCH/wrong.out" ||
    fail "get with a wrong secret" "SignatureDoesNotMatch" "$(cat "$SCRATCH/wrong.out")"
ok "get with a wrong secret (403 SignatureDoesNotMatch)"

code="$(s3 "AKIDUNKNOWN:$SECRET" -o "$SCRATCH/unknown.out" -w '%{http_code}' "$URL/$KEY" || true)"
[ "$code" = "403" ] || fail "get with an unknown key id" "403" "$code"
grep -qF '<Code>InvalidAccessKeyId</Code>' "$SCRATCH/unknown.out" ||
    fail "get with an unknown key id" "InvalidAccessKeyId" "$(cat "$SCRATCH/unknown.out")"
ok "get with an unknown key id (403 InvalidAccessKeyId)"

code="$("$CURL" -q -sS -o "$SCRATCH/unsigned.out" -w '%{http_code}' "$URL/$KEY" || true)"
[ "$code" = "403" ] || fail "unsigned get" "403" "$code"
grep -qF '<Code>AccessDenied</Code>' "$SCRATCH/unsigned.out" ||
    fail "unsigned get" "AccessDenied" "$(cat "$SCRATCH/unsigned.out")"
ok "unsigned get (403 AccessDenied)"

code="$(s3 "$ID:$SECRET" -o "$SCRATCH/bucket.out" -w '%{http_code}' "http://$STORAGE_ADDR/other-bucket/$KEY" || true)"
[ "$code" = "404" ] || fail "get from another bucket" "404" "$code"
grep -qF '<Code>NoSuchBucket</Code>' "$SCRATCH/bucket.out" ||
    fail "get from another bucket" "NoSuchBucket" "$(cat "$SCRATCH/bucket.out")"
ok "get from another bucket (404 NoSuchBucket)"

# --- Read the metrics -------------------------------------------------------------------------------

code="$("$CURL" -q -sS -o "$SCRATCH/storage.metricz" -w '%{http_code}' "http://$STORAGE_ADDR/metricz" || true)"
[ "$code" = "200" ] || fail "metricz of the storage node" "200" "$code"
hits="$(metric "$SCRATCH/storage.metricz" 'tierstore_hits_total{tier="hot",op="get"}')"
case "$hits" in
    '' | 0) fail "metricz of the storage node" 'tierstore_hits_total{tier="hot",op="get"} >= 1' "${hits:-no such line}" ;;
esac
grep -qF 'tierstore_build_info{' "$SCRATCH/storage.metricz" ||
    fail "metricz of the storage node" "tierstore_build_info" "no such line"
ok "metricz of the storage node (hot get hits $hits, tierstore_build_info)"

# --- A build node in front of the storage node ----------------------------------------------------

cat >"$SCRATCH/build.toml" <<EOF
[[interface]]
type   = "s3"
params = { addresses = ["127.0.0.1:0"] }

[server]
proxy_id        = "tierstore-cache-1"
bucket          = "$BUCKET"
access_key_file = "$SCRATCH/access.key"

[local_cache]
path   = "$SCRATCH/cache"
budget = "64MiB"

[cold_store]
kind             = "s3"
bucket           = "$BUCKET"
endpoint         = "http://$STORAGE_ADDR"
credentials_file = "$SCRATCH/access.key"

[[policy]]
prefix = "cas/"
cache  = true
EOF

if "$TS" --config "$SCRATCH/build.toml" --check-config >"$SCRATCH/check.out" 2>&1; then
    ok "check-config of the build node (exit 0)"
else
    fail "check-config of the build node" "exit 0" "exit $? $(cat "$SCRATCH/check.out")"
fi

start "$SCRATCH/build.toml" "$SCRATCH/build.log"
BUILD="$NODE"
BUILD_ADDR="$ADDR"
ok "start of the build node (listen=$BUILD_ADDR)"
ready build
ok "readyz of the build node"

# The first read misses the cache and fills it from the storage node; a later read is a hit. The
# fill may end after the first answer, so the read is repeated until the cache counts a hit.
i=0
while :; do
    code="$(s3 "$ID:$SECRET" -o "$SCRATCH/cached.txt" -w '%{http_code}' "http://$BUILD_ADDR/$BUCKET/$KEY" || true)"
    [ "$code" = "200" ] || fail "get through the build node" "200" "$code $(cat "$SCRATCH/cached.txt")"
    cmp -s "$SCRATCH/hello.txt" "$SCRATCH/cached.txt" ||
        fail "get through the build node" "the bytes put" "$(cat "$SCRATCH/cached.txt")"
    "$CURL" -q -sS -o "$SCRATCH/build.metricz" "http://$BUILD_ADDR/metricz" || true
    hits="$(metric "$SCRATCH/build.metricz" tierstore_cache_hits_total)"
    case "$hits" in '' | 0) ;; *) break ;; esac
    i=$((i + 1))
    [ "$i" -le 600 ] || fail "cache hit" "tierstore_cache_hits_total >= 1" "${hits:-no such line}"
    sleep 0.1
done
misses="$(metric "$SCRATCH/build.metricz" tierstore_cache_misses_total)"
case "$misses" in
    '' | 0) fail "cache miss" "tierstore_cache_misses_total >= 1" "${misses:-no such line}" ;;
esac
ok "get through the build node (misses $misses, then hits $hits)"

NODE="$BUILD"
stop "the build node"
NODE="$STORAGE"
stop "the storage node"

# --- The MCP server of the mount provider ---------------------------------------------------------

INIT='{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-11-25","capabilities":{},"clientInfo":{"name":"verify.sh","version":"1"}}}'
INITED='{"jsonrpc":"2.0","method":"notifications/initialized"}'
LIST='{"jsonrpc":"2.0","id":2,"method":"tools/list"}'
MOUNT='"name":"jobscheduler.provider.v1.MountProvider.Mount"'

printf '%s\n%s\n%s\n' "$INIT" "$INITED" "$LIST" |
    "$TS" mcp stdio --socket "$SCRATCH/no-provider.sock" >"$SCRATCH/mcp.out" 2>"$SCRATCH/mcp.err" ||
    fail "mcp stdio" "exit 0 at the end of its input" "exit $? $(cat "$SCRATCH/mcp.err")"
grep -qF '"protocolVersion":"2025-11-25"' "$SCRATCH/mcp.out" ||
    fail "mcp initialize" '"protocolVersion":"2025-11-25"' "$(cat "$SCRATCH/mcp.out")"
grep -qF "$MOUNT" "$SCRATCH/mcp.out" || fail "mcp tools/list" "$MOUNT" "$(cat "$SCRATCH/mcp.out")"
if grep -qF '"name":"jobscheduler.provider.v1.MountProvider.Prepare"' "$SCRATCH/mcp.out"; then
    fail "mcp tools/list" "no Prepare without --allow-writes" "$(cat "$SCRATCH/mcp.out")"
fi
ok "mcp stdio tools/list (Mount only)"

printf '%s\n%s\n%s\n' "$INIT" "$INITED" "$LIST" |
    "$TS" mcp stdio --socket "$SCRATCH/no-provider.sock" --allow-writes >"$SCRATCH/mcp.out" 2>"$SCRATCH/mcp.err" ||
    fail "mcp stdio --allow-writes" "exit 0 at the end of its input" "exit $? $(cat "$SCRATCH/mcp.err")"
for method in Prepare Mount Release Sweep; do
    want="\"name\":\"jobscheduler.provider.v1.MountProvider.$method\""
    grep -qF "$want" "$SCRATCH/mcp.out" || fail "mcp tools/list --allow-writes" "$want" "$(cat "$SCRATCH/mcp.out")"
done
ok "mcp stdio --allow-writes tools/list (Prepare, Mount, Release, Sweep)"

DISCOVER='{"jsonrpc":"2.0","id":1,"method":"server/discover","params":{"_meta":{"io.modelcontextprotocol/protocolVersion":"2026-07-28","io.modelcontextprotocol/clientCapabilities":{}}}}'
printf '%s\n' "$DISCOVER" |
    "$TS" mcp stdio --socket "$SCRATCH/no-provider.sock" >"$SCRATCH/mcp.out" 2>"$SCRATCH/mcp.err" ||
    fail "mcp server/discover" "exit 0 at the end of its input" "exit $? $(cat "$SCRATCH/mcp.err")"
grep -qF '"supportedVersions":[' "$SCRATCH/mcp.out" ||
    fail "mcp server/discover" '"supportedVersions"' "$(cat "$SCRATCH/mcp.out")"
grep -qF '"2026-07-28"' "$SCRATCH/mcp.out" ||
    fail "mcp server/discover" '"2026-07-28" among the versions' "$(cat "$SCRATCH/mcp.out")"
ok "mcp stdio server/discover (2026-07-28)"

printf 'all steps of SKILL.md gave their answers\n'
