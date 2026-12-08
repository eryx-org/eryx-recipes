#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-2.0-only
# Patch the git source tree for the wasip2 C lane: apply git-wasi.patch (the
# run-command.c backend over eryx:process/run, and two small WASI fixes),
# then git-https.patch on top (live pipes, start_async and remote-curl, for
# HTTP(S)), then git-sigpipe.patch (exit 141 on EPIPE instead of raising
# SIGPIPE, which aborts under wasi-libc). Run from the git source dir by the
# eryx-build C lane (manifest `vendor_patch`). Idempotent. GPL-2.0-only, like
# git; see ../NOTICE.md.
set -euo pipefail

dir="$(dirname "${BASH_SOURCE[0]}")"
# Each patch applies on top of the ones before it, so it only reverses
# cleanly once they're all in: check from the last, and apply whatever is
# missing (a scratch/git from before a later patch has just the earlier).
if git apply --reverse --check "$dir/git-sigpipe.patch" 2>/dev/null; then
    echo "patch-git: already patched"
    exit 0
fi
if ! git apply --reverse --check "$dir/git-https.patch" 2>/dev/null; then
    if ! git apply --reverse --check "$dir/git-wasi.patch" 2>/dev/null; then
        git apply "$dir/git-wasi.patch"
    fi
    git apply "$dir/git-https.patch"
fi
git apply "$dir/git-sigpipe.patch"
