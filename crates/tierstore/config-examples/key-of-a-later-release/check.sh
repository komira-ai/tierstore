#!/bin/sh
# Checks tierstore.toml, beside this script, as a start would read it, and starts nothing. Run it with `sh check.sh` in a directory
# that holds both files, with a `tierstore` on PATH. It writes the key file the file names, with no access for its group or others,
# then prints what `--check-config` prints: the warning for the key this release does not know, and no refusal. `expected.txt` holds that
# output and then the exit status.
umask 077
printf 'AKIDEXAMPLE\nexample-secret-change-me\n' > access.key
tierstore --config tierstore.toml --check-config
