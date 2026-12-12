#!/bin/sh
# Checks tierstore.toml, beside this script, as a start would read it, and starts nothing. Run it with `sh check.sh` in a directory
# that holds both files, with a `tierstore` on PATH. It writes the key files the file names, with no access for their group or
# others: the node's own key and the read-only key of its upstream. Then it prints what `--check-config` prints: nothing for a file a
# start takes. `expected.txt` holds that output and then the exit status.
umask 077
printf 'AKIDEXAMPLE\nexample-secret-change-me\n' > access.key
printf 'AKIDUPSTREAM\nexample-upstream-secret\n' > upstream-read.key
tierstore --config tierstore.toml --check-config
