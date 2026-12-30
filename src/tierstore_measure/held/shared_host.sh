#!/usr/bin/env bash
# The held script of the shared-host measurement (docs/measurements/2026-12-shared-host-plan.md):
# it is run from the root of a checkout of this repository whose .buckconfig.local names the
# farm, to build //src/tierstore_measure:shared_host on the farm once per run, each with a nonce of
# its own so the farm measures again instead of answering from its cache.
#
#   held/shared_host.sh --buck2 <buck2> --out <dir> --nonce <prefix> [--runs <n>] [--run]
#
# Without --run it only prints the builds it would start (a dry run, the default). With --run it
# starts them one after the other and stops at the first that fails. It never forces: a run whose
# report folder <dir>/<prefix>-<i> is already there is refused before any build starts, and it
# removes nothing. It touches no host: the builds run where the farm runs actions.
set -euo pipefail

usage() {
	echo "usage: $0 --buck2 <buck2> --out <dir> --nonce <prefix> [--runs <n>] [--run]" >&2
	exit 2
}

buck2=""
out=""
nonce=""
runs=3
run=0
while [ "$#" -gt 0 ]; do
	case "$1" in
	--buck2 | --out | --nonce | --runs)
		[ "$#" -ge 2 ] || usage
		case "$1" in
		--buck2) buck2="$2" ;;
		--out) out="$2" ;;
		--nonce) nonce="$2" ;;
		--runs) runs="$2" ;;
		esac
		shift 2
		;;
	--run)
		run=1
		shift
		;;
	*)
		echo "$0: unknown argument '$1'" >&2
		usage
		;;
	esac
done

[ -n "$buck2" ] && [ -n "$out" ] && [ -n "$nonce" ] || usage
case "$runs" in
'' | *[!0-9]*)
	echo "$0: --runs takes a whole number, not '$runs'" >&2
	exit 2
	;;
esac
[ "$runs" -ge 1 ] || {
	echo "$0: --runs must be at least 1" >&2
	exit 2
}
case "$nonce" in
*[!A-Za-z0-9._-]*)
	echo "$0: --nonce takes letters, digits, '.', '_' and '-' only, not '$nonce'" >&2
	exit 2
	;;
esac
[ -f src/tierstore_measure/BUCK ] || {
	echo "$0: run it from the root of the repository (no src/tierstore_measure/BUCK here)" >&2
	exit 2
}
[ -f .buckconfig.local ] || {
	echo "$0: no .buckconfig.local here: the build would not reach the farm" >&2
	exit 2
}
[ -x "$buck2" ] || {
	echo "$0: $buck2 is not an executable" >&2
	exit 2
}

for i in $(seq 1 "$runs"); do
	if [ -e "$out/$nonce-$i" ]; then
		echo "$0: $out/$nonce-$i is already there; choose another --nonce or --out" >&2
		exit 2
	fi
done

for i in $(seq 1 "$runs"); do
	cmd=("$buck2" build -c "ts_measure.nonce=$nonce-$i" //src/tierstore_measure:shared_host --out "$out/$nonce-$i")
	if [ "$run" -eq 0 ]; then
		echo "dry run, would start: ${cmd[*]}"
	else
		mkdir -p "$out"
		echo "starting: ${cmd[*]}"
		"${cmd[@]}"
	fi
done

if [ "$run" -eq 0 ]; then
	echo "dry run: nothing was built; add --run to start the builds"
else
	echo "done: the reports are in $out/$nonce-1 to $out/$nonce-$runs (shared-host.md and shared-host.json each)"
fi
