#!/bin/sh
# The command line without audio or a display.
set -eu
B=$1
v=$("$B" --version)
case "$v" in "niruauvi "[0-9]*.[0-9]*.[0-9]*) ;; *) echo "FAIL: --version printed '$v'"; exit 1 ;; esac
# The version is the last word (NIRUX checks it that way).
[ "${v##* }" = "$(awk -F '"' '/^version = / {print $2; exit}' Cargo.toml)" ] || { echo "FAIL: version mismatch"; exit 1; }
"$B" --help | grep -q "niruauvi daemon" || { echo "FAIL: --help"; exit 1; }
set +e
"$B" --bogus >/dev/null 2>&1; [ $? = 2 ] || { echo "FAIL: unknown argument exit"; exit 1; }
"$B" --style disco >/dev/null 2>&1; [ $? = 2 ] || { echo "FAIL: bad style exit"; exit 1; }
env -u DISPLAY "$B" </dev/null >/dev/null 2>&1; [ $? = 1 ] || { echo "FAIL: no terminal, no display"; exit 1; }
set -e
echo "cli-smoke: ok"
